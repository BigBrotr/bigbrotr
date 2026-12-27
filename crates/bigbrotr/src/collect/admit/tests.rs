#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Check, admit};
use bigbrotr_core::{Kind, KindPolicy, Level, Received, Window};
use bigbrotr_net::actor::{self, Fit, IdOutcome, Ids, Limits, Shared, Stop};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::Guard;
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic, synthetic_at};
use bigbrotr_replay::{Config, Hostile, Rate, Server};
use bigbrotr_store::chain;
use bigbrotr_store::testkit::{self, Chains, Manual, TempDb};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use super::super::Resolver;
use super::super::flow::changed;
use super::super::metrics::Verdict;
use super::super::scheduler::samples::Known;
use super::*;
use crate::date::now_ms;
use crate::metrics::SpotKind;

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
        retries: None,
        asked: true,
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
        asked_from: 0,
        fit: Fit::Whole,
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
        asked: true,
        gap_from_ms: None,
        cause: None,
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

/// A copy of `e` as the actor admits it (every kind `full`, the full check), with a permit of 1 byte of a pool of its
/// own: in the bytes that the stage holds, each copy counts 1. Any method but `live` is one of history.
fn copy(e: &Event, relay: RelayId, session: u64, method: Method, recv_ms: i64) -> Report {
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    pool.credit().set(1);
    // The pool of a copy is that of its socket: a recovery `req` of the live one is not made here.
    let kind = match method {
        Method::Live => PoolKind::Live,
        _ => PoolKind::History,
    };
    let permit = pool.try_take(kind, 1).unwrap();
    copy_with(e, relay, session, method, recv_ms, permit)
}

/// A copy of `e` as the actor admits it (every kind `full`, the full check), with `permit`.
fn copy_with(
    e: &Event,
    relay: RelayId,
    session: u64,
    method: Method,
    recv_ms: i64,
    permit: Permit,
) -> Report {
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
    /// The channel of live, on which a test without a word on it sends every report.
    actor: mpsc::Sender<Report>,
    history: mpsc::Sender<Report>,
    stopping: oneshot::Sender<()>,
    stage: JoinHandle<()>,
    chain: JoinHandle<Result<(), bigbrotr_store::Error>>,
    acks: Lanes<watch::Receiver<Option<Ack>>>,
    metrics: AdmitMetrics,
    map: SharedMap,
    tally: stages::Tally,
    /// The board of the stage: the reject counts of each relay's day.
    board: Board,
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
        let (role_read, listed) = reads_at_start(db.store_as("collect").await);
        let (role_want, announcers) = wanted_of(db.store_as("collect").await);
        let read_gate = gate.clone();
        let read: Read = Arc::new(move |keys, refetched| {
            let (role, gate) = (Arc::clone(&role_read), read_gate.clone());
            Box::pin(async move {
                if let Some(g) = gate {
                    drop(g.acquire().await.unwrap());
                }
                role(keys, refetched).await
            })
        });
        let want: Want = Arc::new(move |relay, ids| {
            let (role, gate) = (Arc::clone(&role_want), gate.clone());
            Box::pin(async move {
                if let Some(g) = gate {
                    drop(g.acquire().await.unwrap());
                }
                role(relay, ids).await
            })
        });
        let map: SharedMap = Arc::default();
        let (sinks, inbox) = Inbox::new(64);
        let (actor, history) = (sinks.live, sinks.history);
        for r in first {
            actor.send(r).await.unwrap();
        }
        let Chains {
            rows: items,
            acks,
            cold,
            run: chain,
            ..
        } = testkit::chains(testkit::short(db.writers().await));
        let metrics = AdmitMetrics::default();
        let tally = stages::Tally::new(clock.now_ms(), "all", (0, Duration::ZERO), String::new());
        let board = Board::default();
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(stage(
            inbox,
            items,
            acks.clone(),
            Admission {
                read,
                listed,
                want,
                announcers,
                bounds: Bounds::default(),
                metrics: metrics.clone(),
                queue_max,
                map: Arc::clone(&map),
                shares: Shares::default(),
                hub,
                refused: None,
                board: board.clone(),
                tally: tally.clone(),
                evidence: None,
                provenance: true,
                clock,
                cold,
            },
            stopping_rx,
        ));
        Run {
            actor,
            history,
            stopping,
            stage,
            chain,
            acks,
            metrics,
            map,
            tally,
            board,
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
                changed(&mut self.acks).await;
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

/// A value of each lane that never changes.
pub(super) fn both_lanes<T: Default>() -> Lanes<watch::Receiver<T>> {
    Lanes::each(|_| watch::channel(T::default()).1)
}

/// W of the last acknowledged epoch, in Unix milliseconds; 0 before any.
async fn w_ms(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT coalesce((SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch \
             WHERE writer = 'live' ORDER BY epoch DESC LIMIT 1), 0)",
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

// Property: a walk of which a stretch was not read for its spot check covers only what lies above the highest such
// stretch, and is not `ok`, whoever writes its end: the runner (`Hub::cut_unproved`), or the stage once the runner
// has ended (`Hub::ended`), as when collect stops between the failed read and the end of the walk. An end takes
// the mark once; a session that the runner does not run gets none. Race: the stop of the runner comes between the
// two. Source of truth: the window of a walk's row, "the stretch read and checked" (`bigbrotr_net::walk::Outcome`).
#[test]
fn unread_check_covers_nothing_across_a_stop() {
    let (hub, _toward, _checks) = Hub::new();
    let walk = |id| {
        let Report::SessionEnd(mut e) =
            end_with(id, RelayId(1), Method::Req, (0, 1), 0, BTreeMap::new())
        else {
            panic!("no end");
        };
        e.window = Window {
            t_from: 100,
            t_to: 500,
        };
        e
    };
    for id in [1, 2, 3] {
        hub.run(SessionId(id), RelayId(1), None);
    }
    for (id, top) in [(1, 300), (1, 200), (2, 300), (4, 300)] {
        hub.unproved(SessionId(id), top);
    }
    let read = |e: &SessionEnd| (e.status, e.window.t_from, e.window.t_to);
    let mut of_runner = walk(1);
    hub.cut_unproved(&mut of_runner);
    assert_eq!(read(&of_runner), (Status::Interrupted, 300, 500));
    let mut again = walk(1);
    hub.cut_unproved(&mut again);
    assert_eq!(
        read(&again),
        (Status::Ok, 100, 500),
        "the mark is taken once"
    );

    hub.close();
    let of_stage = |id| read(&hub.ended(walk(id)).expect("the stage writes it"));
    assert_eq!(of_stage(2), (Status::Interrupted, 300, 500));
    assert_eq!(of_stage(3), (Status::Ok, 100, 500), "every stretch read");
    assert_eq!(of_stage(4), (Status::Ok, 100, 500), "not of the runner");
    assert!(hub.state().unproved.is_empty());
}

// Property: the rows of a body that a request of a waiting NEG session brought go at the end of that request, long
// before the final row, in this order: its copy, the `neg` sighting of each relay that announced it and did not serve
// it, then the delete of its `wanted` rows of every announcer. So an epoch sealed between them leaves an announcer its
// row or its sighting, never neither. A body that the map does not hold has no sighting in the
// chain: its rows stay. The announcers are the `wanted` rows when the body came, so a row written after the runner
// asked for the body counts too. Source of truth: docs/spec/collect.md#nip77 ("When a body arrives"),
// and the items this test reads off the chain's
// channel. With provenance `off` the same items go but the `neg` sightings, which the chain of that provenance refuses
// (docs/spec/config.md#provenance: "no relay link of any kind").
#[tokio::test]
async fn rows_go_with_their_request() {
    for provenance in [true, false] {
        runner_rows_with(provenance).await;
    }
}

async fn runner_rows_with(provenance: bool) {
    let (actor, reports) = mpsc::channel(8);
    let (items, mut chain) = testkit::rows();
    let (stopping, stopping_rx) = oneshot::channel();
    let map: SharedMap = Arc::default();
    let events = synthetic(2);
    let Report::Copy { copy: known, .. } = copy(&events[0], RelayId(2), 7, Method::Req, 0) else {
        panic!("no copy");
    };
    write_map(&map).enter(&known, 1);
    let (hub, mut toward, _) = Hub::new();
    let (a, b, c) = (RelayId(1), RelayId(2), RelayId(3));
    // The `wanted` rows as the stage reads them once the body came: C wrote its row of the first body after the runner
    // asked for it.
    let rows = [(events[0].id, vec![a, b, c]), (events[1].id, vec![a, b])];
    let asked = Arc::new(Mutex::new(Vec::new()));
    let announcers: Announcers = {
        let asked = Arc::clone(&asked);
        Arc::new(move |ids: Vec<EventId>, _| {
            asked.lock().unwrap().push(ids.clone());
            let pairs = rows
                .iter()
                .filter(|(id, _)| ids.contains(id))
                .flat_map(|(id, relays)| relays.iter().map(|r| (*id, *r)))
                .collect();
            Box::pin(async move { (pairs, Vec::new()) })
        })
    };
    let stage = tokio::spawn(stage(
        Inbox::one(reports, actor.clone()),
        items,
        both_lanes(),
        Admission {
            read: Arc::new(|_, _| Box::pin(async { Default::default() })),
            listed: none_listed(),
            want: Arc::new(|_, _| Box::pin(async { 0 })),
            announcers,
            bounds: Bounds::default(),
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
            cold: both_lanes(),
        },
        stopping_rx,
    ));
    let now = now_ms();
    hub.run(SessionId(7), a, Some(Sums::default()));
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
    hub.known(vec![events[1].id], now - 4_500);
    actor
        .send(copy(&events[0], b, 7, Method::Req, now - 4_500))
        .await
        .unwrap();
    let fetched = Report::Fetched {
        session: SessionId(7),
        relay: b,
        missed: Vec::new(),
        unsent: Vec::new(),
        refused: false,
        budget: false,
        rejected: BTreeMap::new(),
        violation: false,
    };
    actor.send(fetched).await.unwrap();
    assert!(matches!(toward.recv().await, Some(Toward::Fetched { .. })));
    hub.end(SessionId(7));
    actor.send(ended()).await.unwrap();
    stopping.send(()).unwrap();
    drop(actor);
    let mut seen = Vec::new();
    while let Some(item) = chain.recv().await {
        seen.push(item);
    }
    stage.await.unwrap();

    let x = hex::encode(events[0].id.0);
    let order: Vec<String> = seen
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
            Item::Arrived(relay, ids) => Some(format!(
                "move {} {:?}",
                relay.0,
                ids.iter().map(|id| hex::encode(id.0)).collect::<Vec<_>>()
            )),
            Item::Copy(c, ..) | Item::Raised(c, ..) => Some(format!(
                "copy {} {}",
                c.relay().0,
                hex::encode(c.event().id.0)
            )),
            Item::Session(r, ..) if r.status == Status::Open => None,
            Item::Session(r, ..) => Some(format!("row {}", r.id.0)),
            Item::Watermark(_)
            | Item::Check(_)
            | Item::Sample(_)
            | Item::Transition(_)
            | Item::Retention(_) => None,
        })
        .collect();
    let t = now - 4_500;
    let mut want = vec![
        format!("copy 2 {x}"),
        format!("neg 1 {x} {t}"),
        format!("neg 3 {x} {t}"),
        format!("move 1 [\"{x}\"]"),
        format!("move 2 [\"{x}\"]"),
        format!("move 3 [\"{x}\"]"),
        "row 7".to_owned(),
    ];
    if !provenance {
        want.retain(|i| !i.starts_with("neg "));
    }
    assert_eq!(order, want, "provenance {provenance}");
    // The rows are read once, and only of the body that the map holds.
    assert_eq!(*asked.lock().unwrap(), [vec![events[0].id]]);
}

/// A stage with a hub, as the runner has it, whose announcers name `relays` for each id.
fn hub_stage(
    map: &SharedMap,
    relays: Vec<RelayId>,
) -> (Stage, testkit::Sent, Hub, mpsc::UnboundedReceiver<Toward>) {
    hub_stage_read(map, relays, |_| {})
}

/// `hub_stage`, whose read of the announcers runs `at_read` on the hub before it returns its rows: what the runner
/// does while the stage waits for that read.
fn hub_stage_read(
    map: &SharedMap,
    relays: Vec<RelayId>,
    at_read: impl Fn(&Hub) + Send + Sync + 'static,
) -> (Stage, testkit::Sent, Hub, mpsc::UnboundedReceiver<Toward>) {
    let (hub, toward, _) = Hub::new();
    let of_runner = hub.clone();
    let announcers: Announcers = Arc::new(move |ids: Vec<EventId>, _| {
        let pairs = ids
            .iter()
            .flat_map(|id| relays.iter().map(|r| (*id, *r)))
            .collect();
        at_read(&of_runner);
        Box::pin(async move { (pairs, Vec::new()) })
    });
    let (items, chain) = testkit::rows();
    let s = Stage::new(
        items,
        Admission {
            read: Arc::new(|_, _| Box::pin(async { Default::default() })),
            listed: none_listed(),
            want: Arc::new(|_, _| Box::pin(async { 0 })),
            announcers,
            bounds: Bounds::default(),
            metrics: AdmitMetrics::default(),
            queue_max: 8,
            map: Arc::clone(map),
            hub: Some(hub.clone()),
            refused: None,
            board: Board::default(),
            shares: Shares::default(),
            tally: stages::Tally::default(),
            evidence: None,
            provenance: true,
            clock: Arc::new(chain::Wall),
            cold: both_lanes(),
        },
    );
    (s, chain, hub, toward)
}

// Property: a NIP-77 session that ends before its first request, as at each failed dial, leaves nothing in the hub: it gets
// no final row that takes what the session proves. Source of truth: the fields of the hub.
#[tokio::test]
async fn an_end_with_no_request_leaves_nothing() {
    let (mut s, _chain, hub, _toward) = hub_stage(&Arc::default(), Vec::new());
    let (a, now) = (RelayId(1), now_ms());
    for n in 1..=100 {
        hub.run(SessionId(n), a, Some(Sums::default()));
        assert!(s.report(open(n, a, Method::Neg, "{}", now)).await.is_ok());
        let end = || {
            let mut e = end_with(n, a, Method::Neg, (now, now), 0, BTreeMap::new());
            if let Report::SessionEnd(e) = &mut e {
                e.status = Status::Interrupted;
                e.asked = false;
                e.window = bigbrotr_core::Window::EMPTY;
            }
            e
        };
        // The end of the actor, then the final one of the runner.
        assert!(s.report(end()).await.is_ok());
        hub.tally(SessionId(n));
        hub.end(SessionId(n));
        assert!(s.report(end()).await.is_ok());
    }
    let state = hub.state();
    assert_eq!((state.proved.len(), state.sessions.len()), (0, 0));
}

/// The NEG session `n` of `relay`, which the runner runs, opens, and its actor asks the samples.
async fn neg_session(s: &mut Stage, hub: &Hub, n: u64, relay: RelayId) {
    hub.run(SessionId(n), relay, Some(Sums::default()));
    assert!(
        s.report(open(n, relay, Method::Neg, "{}", now_ms()))
            .await
            .is_ok()
    );
    let (reply, given) = oneshot::channel();
    let samples = Report::Samples {
        session: SessionId(n),
        window: ALL,
        cut: false,
        reply,
    };
    assert!(s.report(samples).await.is_ok());
    assert!(given.await.is_ok());
}

/// Every second.
const ALL: Window = Window {
    t_from: 0,
    t_to: u64::MAX,
};

/// The need list `ids` of the piece `window` of the NEG session `n`, where its relay has `remote_ids` ids, and the
/// answer to it.
fn piece(
    n: u64,
    window: Window,
    remote_ids: u64,
    ids: &[EventId],
) -> (Report, oneshot::Receiver<Took>) {
    let (reply, took) = oneshot::channel();
    let need = Report::Need {
        session: SessionId(n),
        window,
        remote_ids,
        local: 0,
        shared: None,
        ids: ids.to_vec(),
        room: bigbrotr_net::neg::ListPermit::default(),
        reply,
    };
    (need, took)
}

/// `piece` of all the window of the session.
fn need_list(n: u64, ids: &[EventId]) -> Report {
    piece(n, ALL, u64::try_from(ids.len()).unwrap(), ids).0
}

/// The need list of the NEG session `n`: `ids`, whose bodies the map does not hold yet, to its end in the line.
async fn need_of(s: &mut Stage, n: u64, ids: &[EventId]) {
    assert!(s.report(need_list(n, ids)).await.is_ok());
    assert!(s.line_out().await.is_ok());
}

/// The actor's end of the NEG session `n` of `relay`.
fn neg_end(n: u64, relay: RelayId, status: Status) -> Report {
    let now = now_ms();
    let mut end = end_with(n, relay, Method::Neg, (now, now + 1), 0, BTreeMap::new());
    if let Report::SessionEnd(e) = &mut end {
        e.status = status;
    }
    end
}

/// `bodies` came: the stage reads their announcers and sends their rows.
async fn come(s: &mut Stage, bodies: Vec<Body>) {
    let hub = s.hub.clone().unwrap();
    hub.state().leaves(bodies.iter().map(|b| &b.id));
    s.rows(bodies);
    assert!(s.line_out().await.is_ok());
}

/// The sightings and deletes that went to the chain, with each id as its place in `events`: `neg R n` and
/// `move R [n, ..]`.
fn seen(chain: &mut testkit::Sent, events: &[Event]) -> Vec<String> {
    let name = |id: &EventId| events.iter().position(|e| e.id == *id).unwrap();
    let mut out = Vec::new();
    while let Some(item) = chain.try_recv() {
        out.push(item);
    }
    out.iter()
        .filter_map(|i| match i {
            Item::Announced { id, relay, .. } => {
                Some(format!("neg {} {}", relay.0, name(&id.id())))
            }
            Item::Arrived(relay, ids) => Some(format!(
                "move {} {:?}",
                relay.0,
                ids.iter().map(name).collect::<Vec<_>>()
            )),
            _ => None,
        })
        .collect()
}

/// The body of `e`, served by `server`.
fn body_of(e: &Event, server: RelayId) -> Body {
    Body {
        id: e.id,
        server: Some(server),
        at_ms: now_ms(),
        refetch: false,
    }
}

/// `events` enter the map: their bodies are known.
fn known(map: &SharedMap, events: &[Event]) {
    for e in events {
        let Report::Copy { copy: c, .. } = copy(e, RelayId(9), 1, Method::Req, 0) else {
            panic!("no copy");
        };
        write_map(map).enter(&c, 1);
    }
}

// Property: a body that comes on another relay while an announcer's NEG session that wanted the id waits for its
// end gives that announcer its `neg` sighting, and the delete of its `wanted` row after it, only with that end: the
// sighting when the samples passed. A session that failed a check voids the rows that it wanted: a body of one of
// them gives the relay no sighting, held or not, only the delete, until the runner, which deletes those rows,
// takes the Tally of the session; the void rows are the list that the runner deletes. After that a row of the
// relay is a claim again: one of an earlier session, or of a later session of the relay that wants the id again.
// A relay with no NEG session gets both at once, the relay that served the body only the delete.
// Race: bodies before the ends and after them, one after the failed end and before the runner has deleted its
// rows (#1886). Hostile: the announcer whose need sample failed (`violation`).
// Source of truth: docs/spec/collect.md#nip77 ("Announced is not served", "When a body arrives"), #spot-checks
// ("What a failed check does"); the items this test reads off the chain's channel.
#[tokio::test]
async fn arrival_waits_for_samples() {
    let events = synthetic(4);
    let map: SharedMap = Arc::default();
    // A and D announced each id in a NEG session; F has no session; S served each body.
    let (a, d, f, server) = (RelayId(1), RelayId(2), RelayId(3), RelayId(9));
    let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![a, d, f, server]);
    neg_session(&mut s, &hub, 7, a).await;
    neg_session(&mut s, &hub, 8, d).await;
    let ids = |of: &[usize]| -> Vec<EventId> { of.iter().map(|n| events[*n].id).collect() };
    need_of(&mut s, 7, &ids(&[0, 1])).await;
    need_of(&mut s, 8, &ids(&[0, 1, 3])).await;
    known(&map, &events[..3]);
    let body = |n: usize| body_of(&events[n], server);
    come(&mut s, vec![body(0)]).await;
    assert_eq!(
        seen(&mut chain, &events),
        ["neg 3 0", "move 3 [0]", "move 9 [0]"]
    );
    assert_eq!(hub.void_rows(SessionId(8)), None);
    assert!(s.report(neg_end(8, d, Status::Violation)).await.is_ok());
    // The body that D's session held gives D no sighting: its row is void, with every row that the session wanted.
    assert_eq!(seen(&mut chain, &events), ["move 2 [0]"]);
    let mut void = ids(&[0, 1, 3]);
    void.sort_unstable();
    assert_eq!(hub.void_rows(SessionId(8)).as_deref(), Some(&void[..]));
    // The runner deletes D's void rows: a body that comes meanwhile gives D no sighting.
    come(&mut s, vec![body(1)]).await;
    assert_eq!(
        seen(&mut chain, &events),
        ["neg 3 1", "move 2 [1]", "move 3 [1]", "move 9 [1]"]
    );
    // The rows are deleted: the runner takes D's Tally and sends D's final row, past W.
    assert!(hub.tally(SessionId(8)).is_some());
    assert_eq!(hub.void_rows(SessionId(8)), None);
    hub.end(SessionId(8));
    s.w_ms = i64::MAX;
    assert!(s.report(neg_end(8, d, Status::Violation)).await.is_ok());
    assert!(!s.sessions.contains_key(&SessionId(8)));
    assert_eq!(seen(&mut chain, &events), Vec::<String>::new());
    assert!(s.report(neg_end(7, a, Status::Ok)).await.is_ok());
    assert_eq!(
        seen(&mut chain, &events),
        ["neg 1 0", "neg 1 1", "move 1 [0, 1]"]
    );
    // D's row of the third body is not of the failed session: D gets its sighting.
    come(&mut s, vec![body(2)]).await;
    assert_eq!(
        seen(&mut chain, &events),
        [
            "neg 1 2",
            "neg 2 2",
            "neg 3 2",
            "move 1 [2]",
            "move 2 [2]",
            "move 3 [2]",
            "move 9 [2]"
        ]
    );
    // A later session of D wants the fourth id again: the row is its claim, and the body gives D its sighting
    // with that session's end.
    neg_session(&mut s, &hub, 11, d).await;
    need_of(&mut s, 11, &ids(&[3])).await;
    known(&map, &events[3..]);
    come(&mut s, vec![body(3)]).await;
    assert_eq!(
        seen(&mut chain, &events),
        [
            "neg 1 3",
            "neg 3 3",
            "move 1 [3]",
            "move 3 [3]",
            "move 9 [3]"
        ]
    );
    assert!(s.report(neg_end(11, d, Status::Ok)).await.is_ok());
    assert_eq!(seen(&mut chain, &events), ["neg 2 3", "move 2 [3]"]);
}

// Property: the void of a failed NEG session holds for a body whose announcers are read while the void ends. The
// read returns D's row, as PostgreSQL read it before the runner's delete took it, and before the read returns
// the runner has deleted the rows and taken the Tally of the session: D gets no sighting. Race: the end of the
// void between the stage's two reads; with the void read after the announcers, D gets a `neg` sighting of a
// session that failed its samples. Hostile: the announcer whose have sample failed
// (`inconsistent`). Source of truth: docs/spec/collect.md#spot-checks ("What a failed check does": its `neg`
// sightings are dropped) and #1886; the items this test reads off the chain's channel.
#[tokio::test]
async fn void_ends_while_announcers_are_read() {
    let events = synthetic(1);
    let map: SharedMap = Arc::default();
    let (d, f, server) = (RelayId(2), RelayId(3), RelayId(9));
    let at_read = |hub: &Hub| {
        hub.tally(SessionId(8));
    };
    let (mut s, mut chain, hub, _toward) = hub_stage_read(&map, vec![d, f, server], at_read);
    neg_session(&mut s, &hub, 8, d).await;
    need_of(&mut s, 8, &[events[0].id]).await;
    assert!(s.report(neg_end(8, d, Status::Inconsistent)).await.is_ok());
    assert!(hub.void_rows(SessionId(8)).is_some());
    known(&map, &events);
    come(&mut s, vec![body_of(&events[0], server)]).await;
    assert_eq!(
        hub.void_rows(SessionId(8)),
        None,
        "the void ended at the read"
    );
    assert_eq!(
        seen(&mut chain, &events),
        ["neg 3 0", "move 2 [0]", "move 3 [0]", "move 9 [0]"]
    );
}

// Property: a body keeps the name that its sightings need although the map drops its id while PostgreSQL reads its
// announcers: the stage takes the names of a batch before that read, so each body still gives its announcer the sighting.
// Source of truth: docs/spec/collect.md#nip77 ("When a body arrives"); the items this test reads off the chain's
// channel.
#[tokio::test]
async fn bodies_named_before_the_map_drops_them() {
    let events = synthetic(2);
    let map: SharedMap = Arc::default();
    let (a, f) = (RelayId(1), RelayId(3));
    let at_read = {
        let map = Arc::clone(&map);
        move |_: &Hub| *write_map(&map) = Recent::default()
    };
    let (mut s, mut chain, hub, _toward) = hub_stage_read(&map, vec![f], at_read);
    neg_session(&mut s, &hub, 7, a).await;
    let now = now_ms();
    known(&map, &events);
    for e in &events {
        assert!(s.report(copy(e, a, 7, Method::Req, now)).await.is_ok());
    }
    assert_eq!(s.line.len(), 0, "the two wait for a batch");
    assert!(s.tick(now).await.is_ok());
    assert!(s.line_out().await.is_ok());
    let held = |e: &Event| read_map(&map).known_id(&e.id).is_some();
    assert!(!events.iter().any(held), "the map dropped both");
    assert_eq!(
        seen(&mut chain, &events),
        ["neg 3 0", "neg 3 1", "move 3 [0, 1]"]
    );
}

/// A copy of `e`, of a kind at `skip`, that net reports (`Report::Skipped`).
fn skipped_copy(e: &Event, relay: RelayId, session: u64, recv_ms: i64) -> Report {
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    Report::Skipped(Skipped {
        relay,
        session: SessionId(session),
        event: e.clone(),
        recv_ms,
        permit: pool.try_take(PoolKind::Live, 1).unwrap(),
    })
}

// Property: a copy of a kind at `skip` makes its id skipped only when the id is the SHA-256 of its content
// (docs/spec/collect.md#skipped-id), so a need list counts a true skipped id as present and still wants the event whose
// id a relay named under a skipped kind; and a skipped copy that arrives on another socket while a NEG session wants
// its id deletes the rows of its id with no `neg` sighting. Hostile: F names the id of the kept event K under kind 7.
// Race: S2 is wanted by the open session D, and its copy comes on a live socket of R before D ends. Source of truth:
// `Event::computed_id` (NIP-01), the rule of docs/spec/collect.md#skipped-id by hand, and the items this test reads off
// the chain's channel.
#[tokio::test]
async fn skipped_forged_id_not_held() {
    let events = synthetic(3);
    let kept = &events[0];
    let skipped = as_kind(&events[1], 7);
    let late = as_kind(&events[2], 7);
    let mut forged = as_kind(kept, 7);
    forged.id = kept.id;
    let names = [kept.clone(), skipped.clone(), late.clone()];
    let (d, r) = (RelayId(2), RelayId(5));
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![d]);
    let now = now_ms();
    assert!(
        s.report(open(1, r, Method::Live, "{}", now)).await.is_ok(),
        "the live socket of R"
    );
    assert!(s.report(skipped_copy(&forged, r, 1, now)).await.is_ok());
    assert!(s.report(skipped_copy(&skipped, r, 1, now)).await.is_ok());
    assert!(
        !read_map(&map).skipped(&kept.id),
        "a forged id never enters"
    );
    assert!(read_map(&map).known_id(&kept.id).is_none());
    assert!(read_map(&map).skipped(&skipped.id));

    neg_session(&mut s, &hub, 8, d).await;
    need_of(&mut s, 8, &[kept.id, skipped.id, late.id]).await;
    {
        let state = hub.state();
        assert!(state.tallies.is_open(&kept.id), "K is wanted and fetched");
        assert!(!state.tallies.is_open(&skipped.id), "S is present");
    }
    assert_eq!(seen(&mut chain, &names), Vec::<String>::new());
    assert!(s.report(skipped_copy(&late, r, 1, now)).await.is_ok());
    assert!(s.line_out().await.is_ok());
    assert!(read_map(&map).skipped(&late.id));
    assert_eq!(seen(&mut chain, &names), ["move 2 [2]"]);
}

// Property: the end of a NEG session of the runner that failed a check, which the actor reports after the runner
// has ended, is written `interrupted` with an empty window, never with the status of the failed check: the runner
// deletes none of its `wanted` rows, and a final row with that status goes only after the delete. Race: the stop
// of the runner between the need list of the session and its end. Hostile: the failed checks (`inconsistent`,
// `violation`). Source of truth: `Store::unwant` ("The order of the caller": the final row of the session goes
// only after the `Ok`); docs/spec/collect.md#nip77 (an `interrupted` end keeps its rows); the final row this test
// reads off the chain's channel.
#[tokio::test]
async fn failed_end_after_the_runner_is_interrupted() {
    let events = synthetic(1);
    let d = RelayId(2);
    for status in [Status::Inconsistent, Status::Violation] {
        let map: SharedMap = Arc::default();
        let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![d]);
        neg_session(&mut s, &hub, 8, d).await;
        need_of(&mut s, 8, &[events[0].id]).await;
        hub.close();
        s.w_ms = i64::MAX;
        assert!(s.report(neg_end(8, d, status)).await.is_ok());
        assert_eq!(hub.void_rows(SessionId(8)), None);
        let mut rows = Vec::new();
        while let Some(item) = chain.try_recv() {
            if let Item::Session(row, ..) = item
                && row.status != Status::Open
            {
                rows.push((row.status, row.t_from == row.t_to));
            }
        }
        assert_eq!(rows, [(Status::Interrupted, true)], "{status:?}");
    }
}

// Property: of two NEG sessions of one relay that wanted an id and wait for their end, the one that started first
// takes its body that came on another relay, whatever order the stage keeps its sessions in: its end gives the sighting, never the end
// of the other. Race: two sessions of one relay open at once, the later one ending first. Source of truth: the
// rule of `Stage::waiting` (the smaller session id, given in start order by `bigbrotr_net::actor`); the items this
// test reads off the chain's channel. Sixteen stages, each with its own map order: a pick by that order fails one
// of them with probability 1 - 2^-16.
#[tokio::test]
async fn arrival_goes_to_first_waiting_session() {
    let events = synthetic(1);
    let (r, server) = (RelayId(5), RelayId(9));
    for _ in 0..16 {
        let map: SharedMap = Arc::default();
        let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![r, server]);
        neg_session(&mut s, &hub, 21, r).await;
        neg_session(&mut s, &hub, 20, r).await;
        need_of(&mut s, 21, &[events[0].id]).await;
        need_of(&mut s, 20, &[events[0].id]).await;
        known(&map, &events);
        come(&mut s, vec![body_of(&events[0], server)]).await;
        assert_eq!(seen(&mut chain, &events), ["move 9 [0]"]);
        assert!(s.report(neg_end(21, r, Status::Ok)).await.is_ok());
        assert_eq!(seen(&mut chain, &events), Vec::<String>::new());
        assert!(s.report(neg_end(20, r, Status::Ok)).await.is_ok());
        assert_eq!(seen(&mut chain, &events), ["neg 5 0", "move 5 [0]"]);
    }
}

// Property: a NEG session that held the body of an id that it wanted deletes the row with any end, so no row stays
// for good: with an end that proves nothing (each status but `ok`, `inconsistent` and `violation`) the relay gets
// the sighting, as the row stays a claim of the relay; with a failed check it gets none. A body for a row of an
// earlier session of the relay is not held: its sighting and delete go at once. Hostile: the session whose have
// sample failed (`inconsistent`). Restricted: no case, the stage reads no kind here. Source of truth:
// docs/spec/collect.md#nip77 ("When a body arrives": its wanted rows are deleted), #spot-checks ("What a failed
// check does": the session's own `wanted` rows are deleted); the items this test reads off the chain's channel.
#[tokio::test]
async fn arrival_row_goes_on_every_end() {
    let events = synthetic(3);
    let (t, server) = (RelayId(4), RelayId(9));
    let unproved = Status::ALL
        .into_iter()
        .filter(|s| !matches!(s, Status::Ok | Status::Inconsistent | Status::Violation));
    for (n, status) in (40..).zip(unproved) {
        let map: SharedMap = Arc::default();
        let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![t, server]);
        neg_session(&mut s, &hub, n, t).await;
        need_of(&mut s, n, &[events[0].id]).await;
        known(&map, &events[..1]);
        come(&mut s, vec![body_of(&events[0], server)]).await;
        assert_eq!(seen(&mut chain, &events), ["move 9 [0]"]);
        assert!(s.report(neg_end(n, t, status)).await.is_ok());
        assert_eq!(
            seen(&mut chain, &events),
            ["neg 4 0", "move 4 [0]"],
            "{status:?}"
        );
    }
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![t, server]);
    neg_session(&mut s, &hub, 31, t).await;
    need_of(&mut s, 31, &[events[2].id]).await;
    known(&map, &events[1..]);
    // The row of the second body is of an earlier session of T: its sighting and delete go now.
    come(
        &mut s,
        vec![body_of(&events[1], server), body_of(&events[2], server)],
    )
    .await;
    assert_eq!(
        seen(&mut chain, &events),
        ["neg 4 1", "move 4 [1]", "move 9 [1, 2]"]
    );
    assert!(s.report(neg_end(31, t, Status::Inconsistent)).await.is_ok());
    assert_eq!(seen(&mut chain, &events), ["move 4 [2]"]);
}

// Property: with provenance `off` the end of a NEG session sends no `neg` item for the body that it held, as the
// chain of that provenance ends the run at one. The delete of the row goes all the same, and the Tally of the
// session gets the sighting, so the id cannot count as unserved. The actor asks no sample then, so the `ok` end
// proves nothing and the held body is a claim of the relay, as in `arrival_row_goes_on_every_end`. Race: the body
// comes on another relay while the session waits for its end.
// Source of truth: docs/spec/config.md#provenance ("no sighting at all, and no relay link of any kind"),
// docs/spec/collect.md#nip77 ("When a body arrives": its wanted rows are deleted; "Unserved ids"); the items this
// test reads off the chain's channel.
#[tokio::test]
async fn held_arrival_with_provenance_off() {
    let events = synthetic(1);
    let (t, server) = (RelayId(4), RelayId(9));
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![t, server]);
    s.provenance = false;
    hub.run(SessionId(50), t, Some(Sums::default()));
    assert!(
        s.report(open(50, t, Method::Neg, "{}", now_ms()))
            .await
            .is_ok()
    );
    need_of(&mut s, 50, &[events[0].id]).await;
    known(&map, &events);
    come(&mut s, vec![body_of(&events[0], server)]).await;
    assert_eq!(seen(&mut chain, &events), ["move 9 [0]"]);
    assert!(hub.open_in(SessionId(50), &events[0].id));
    assert!(s.report(neg_end(50, t, Status::Ok)).await.is_ok());
    assert_eq!(seen(&mut chain, &events), ["move 4 [0]"]);
    assert!(!hub.open_in(SessionId(50), &events[0].id));
}

// Property: a final row goes to the chain only after a W at or past its end, so no acknowledged epoch holds a
// session that ends after its W; after the last actor ends, W is the end of the last session.
// Source of truth: the invariant `sessions_beyond_data` of docs/spec/cli.md#doctor (no closed session ends after
// W) and the clean stop of docs/spec/collect.md#live ("each session closes at the last confirmed instant W").
#[tokio::test]
async fn final_rows_wait_for_w() {
    let (actor, reports) = mpsc::channel(8);
    let (items, mut chain) = testkit::rows();
    let (stopping, stopping_rx) = oneshot::channel();
    let stage = tokio::spawn(stage(
        Inbox::one(reports, actor.clone()),
        items,
        both_lanes(),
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
    assert!(matches!(seen.last(), Some(Item::Session(row, ..)) if row.ended_ms == later));
    assert!(matches!(seen[seen.len() - 2], Item::Watermark(w) if w == later));
}

/// The read of a need list in a stage with no engine: no body of it is stored.
fn none_listed() -> Listed {
    Arc::new(|_| Box::pin(async { Vec::new() }))
}

/// The admission of a stage with no engine: every known read finds nothing, and no `wanted` row is written.
fn bare() -> Admission {
    Admission {
        read: Arc::new(|_, _| Box::pin(async { Default::default() })),
        listed: none_listed(),
        want: Arc::new(|_, _| Box::pin(async { 0 })),
        announcers: Arc::new(|_, _| Box::pin(async { Rows::default() })),
        bounds: Bounds::default(),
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
        cold: both_lanes(),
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
fn sent(chain: &mut testkit::Sent, w: &mut i64) -> Vec<(u64, Change)> {
    let mut out = Vec::new();
    while let Some(item) = chain.try_recv() {
        match item {
            Item::Watermark(ms) => *w = (*w).max(ms),
            Item::Session(row, _, pos) if row.status != Status::Open => {
                assert!(row.ended_ms <= *w, "{row:?} sent before W {w}");
                out.push((row.id.0, pos));
            }
            _ => {}
        }
    }
    out
}

// Property: the rows of the spot checks of a session go to the chain just before its final row, in the order of the
// checks, so the chain puts them in the epoch of that row; none goes before W covers the end. An id whose request did
// not go out, which the actor does not report, has none. The final row has the sum of the missing known ids of its
// stretches. Race: an end that waits for W; a count that comes after the end of the session. Source of truth:
// docs/spec/data.md#samples ("Rules"), docs/spec/collect.md#spot-checks ("`missing_known`") and the items that this
// test reads off the chain's channel.
#[tokio::test]
async fn samples_before_final() {
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, _toward) = hub_stage(&map, Vec::new());
    let (relay, session) = (RelayId(1), SessionId(7));
    let events = synthetic(4);
    let of = |i: usize| Known {
        id: events[i].id,
        kind: events[i].kind,
        created_at: events[i].created_at,
    };
    hub.run(session, relay, None);
    s.report(open(7, relay, Method::Req, "{}", 1_000))
        .await
        .ok()
        .unwrap();
    let checks = [
        (
            vec![
                (SpotKind::Walk, vec![of(0)]),
                (SpotKind::Elsewhere, vec![of(1)]),
            ],
            vec![(0, IdOutcome::NotServed), (1, IdOutcome::NotCheckable)],
        ),
        (
            vec![(SpotKind::Walk, vec![of(2), of(3)])],
            vec![(2, IdOutcome::Served)],
        ),
    ];
    for ((asked, came), missing) in checks.into_iter().zip([40, 17]) {
        hub.missing_known(session, missing);
        hub.sampled(session, Sampled(asked));
        let ids = came.into_iter().map(|(i, outcome)| CheckedId {
            id: events[i].id,
            outcome,
            asked_ms: 2_000 + i64::try_from(i).unwrap(),
        });
        let ids = ids.collect();
        let reply = None;
        let checked = Report::Checked {
            session,
            ids,
            reply,
        };
        s.report(checked).await.ok().unwrap();
    }
    s.report(end(7, 1_000, 5_000)).await.ok().unwrap();
    hub.end(session);
    hub.missing_known(session, 5);
    s.report(end(7, 1_000, 5_000)).await.ok().unwrap();
    let mut rows = || {
        let mut rows = Vec::new();
        while let Some(item) = chain.try_recv() {
            match item {
                Item::Sample(s) => {
                    assert_eq!((s.relay, s.session), (relay, session));
                    let i = events.iter().position(|e| e.id == s.id).unwrap();
                    assert_eq!(
                        (s.created_at, s.kind),
                        (events[i].created_at, events[i].kind)
                    );
                    rows.push(format!(
                        "{i} {:?} {:?} {}",
                        s.claim, s.outcome, s.asked_at_ms
                    ));
                }
                Item::Session(r, ..) if r.status != Status::Open => {
                    rows.push(format!("final {}", r.missing_known));
                }
                _ => {}
            }
        }
        rows
    };
    s.advance(4_999).await.ok().unwrap();
    assert!(rows().is_empty());
    s.advance(5_000).await.ok().unwrap();
    assert_eq!(
        rows(),
        [
            "0 Known NotServed 2000",
            "1 Elsewhere NotCheckable 2001",
            "2 Known Served 2002",
            "final 57"
        ]
    );
}

// Property: the stage sends the final rows that move one cursor in the order in which the actor reported them,
// also when a later row has the earlier `ended` (the pause limit ends a live session in the past): with W between
// the two ends, the later row waits for the earlier one, and both go, in report order, at the advance of W that
// covers the first, at the answer of the read that frees the first, and at the drain of a stop. A row of another
// relay does not wait for them. Hostile: the relay answers its gap (a clear) after the session that opened it, and
// its answer ended first. Race: the drain of a stop comes while both rows are held. Source of truth: the report
// order that the test gave (docs/spec/flow.md#move-order, "The two waits"); no row before a W that covers its end
// (docs/spec/collect.md#live).
#[tokio::test]
async fn final_rows_keep_order() {
    let (a, b) = (RelayId(1), RelayId(2));
    let (items, mut chain) = testkit::rows();
    let mut s = Stage::new(items, bare());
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

    // At the answer of the read: the first row has a copy that waits for its answer, W covers both rows.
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
    let read = s.next_read(true).await.ok().flatten();
    assert!(read.is_some());
    s.answered(Default::default()).await.ok().unwrap();
    assert_eq!(
        sent(&mut chain, &mut w),
        [(4, Change::Set(6_000)), (5, Change::Clear)]
    );

    // At the drain of a stop, through the stage of the role: the first row ends after every W of the run.
    let (actor, reports) = mpsc::channel(8);
    let (items, mut chain) = testkit::rows();
    let (stopping, stopping_rx) = oneshot::channel();
    let stage = tokio::spawn(stage(
        Inbox::one(reports, actor.clone()),
        items,
        both_lanes(),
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
        while !matches!(seen.last(), Some(Item::Session(row, ..)) if row.id == SessionId(9)) {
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
            Item::Session(row, _, pos) => Some((row.id.0, *pos)),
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
            Item::Session(row, ..) if row.status != Status::Open => out.push((w, row.ended_ms)),
            _ => {}
        }
    }
    out
}

// Property: with the queue of the known read held full, a live copy whose id the map does not know is written at once, a
// history copy waits, and a stop that comes while copies wait for their answer still writes and counts each one.
// A live copy of an id that waits in the queue, from the same relay, brings the one body: the history copy then
// becomes a sighting only. Every copy has one verdict, and W never passes a live copy that waits.
// Source of truth: docs/spec/collect.md#dedupe-map ("When the queue is full, history waits. A live copy never
// waits"; one body per id), the copies this test sends, and the record read as the admin user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_queue_live_never_waits() {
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
    assert_eq!(run.metrics.known_queue.get(), 2);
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
    assert_eq!(metrics.known_queue.get(), 0);
}

// stages::tally_by_path. Property: each copy that the stage sends to the chain counts once in the tally of the stage
// summary, by how its verdict came: by the map with no read, by a known read that found the body, as a new body after a
// read, or by the chain, for a live copy of an id that the map lacks; while copies wait, the summary shows the ids in
// the queue, the bytes of every waiting copy, and the age of the first. No body has a second row, so the share of
// repeated bodies is 0. Source of truth: docs/spec/collect.md#dedupe-map ("When the queue is full, history waits. A
// copy of a live subscription never takes this read"), docs/spec/api.md#res-status (`dedupe_hit_share`), the verdict
// counter of the stage, the copies this test sends, and `events` read by SQL with its merges stopped. Hostile: a live
// copy of a stored id while the queue is full. Race: that live copy and the history copy of the same id that waits for
// its answer. Restricted: the known read is held. The stage runs on a clock that the test holds at one instant, and the
// test reads the summary at that instant: the shares of the last minute hold every copy, whatever time the engines take
// (#2069: on the wall clock, a wait of over 60 s between the two live copies and the end left them out of `new_share`).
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
    let run_metrics = run.metrics.clone();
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
        || async { count(&db, &rows(l1)).await == 1 && sightings_of(&db, stored).await == 2 },
    )
    .await;
    let c = run.tally.collect(now, &stages::Reading::default());
    assert_eq!(
        (c.stages.dedupe.waiting, c.stages.admission.queue_bytes),
        (2, 3),
        "two ids in the queue, three waiting copies of one byte each"
    );
    assert!(
        c.stages.dedupe.oldest_ms >= 5 && c.stages.admission.oldest_ms >= 5,
        "{c:?}"
    );

    gate.add_permits(16);
    run.until("the answers of the read", || async {
        count(&db, "SELECT count() FROM events").await == 4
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
    run.until("the verdicts", async || {
        verdicts(&run_metrics, "known") + verdicts(&run_metrics, "new") == 6
    })
    .await;
    let (tally, acks) = (run.tally.clone(), run.acks.clone());
    let (stage, chain, metrics) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();

    tally.ack(now, Lane::Live, &acks.live.borrow().unwrap());
    let c = tally.collect(now, &stages::Reading::default());
    let (known, new) = (verdicts(&metrics, "known"), verdicts(&metrics, "new"));
    assert_eq!((known, new), (3, 3));
    assert_eq!(tally.copies(), known + new);
    // Of the three copies of known ids, the map answered one (l1) with no read.
    assert_eq!(c.ingest.dedupe_hit_share, 1.0 / 3.0);
    assert_eq!(c.stages.admission.new_share, 0.5);
    assert_eq!(
        (c.stages.dedupe.waiting, c.stages.admission.queue_bytes),
        (0, 0)
    );
    let repeated = count(&db, "SELECT toUInt64(count() - uniqExact(id)) FROM events").await;
    assert_eq!(repeated, 0);
    assert_eq!(c.ingest.repeated_bodies_share, 0.0);
}

/// The ids of the copies of `pending`, in order.
fn ids_of(pending: &[Pending]) -> Vec<EventId> {
    pending.iter().map(|p| p.copy.event().id).collect()
}

/// The answer of the known read in flight of `s`: its ids whose event is in `stored`.
fn answer(s: &Stage, stored: &[&Event]) -> HashSet<EventId> {
    let ids = s.asked.iter().map(|p| p.copy.event().id);
    ids.filter(|id| stored.iter().any(|e| e.id == *id))
        .collect()
}

// Property: a later copy of an id is no copy that needed a read of the engine when an earlier copy brought the id
// into the map while it waited. Two relays send two ids: `stored`, whose body the engine holds and the map does not
// know (a restart), and `new`. The second copy of `stored` comes while the read of the first is in flight; both copies
// of `new` wait for the next read. The first read finds `stored`: one copy resolved by a read. Its second copy goes to
// the chain at that answer, by the map, and no read asks it again; in the next read the map answers the second copy of
// `new` after its first entered it. So 2 of the 3 copies of known ids are resolved by the map (before #2164 none: the
// second copy of `stored` was read again and the second copy of `new` counted as resolved by the read). Hostile: the
// copies of one id from two relays in one batch. Race: a copy that comes while the read of its id is in flight. Source
// of truth: docs/spec/api.md#res-status (`dedupe_hit_share`: the received events that the map answered without a read
// of the engine), docs/spec/collect.md#dedupe-map ("A found id is a known copy"; "A not-found id is a new body"), the
// keys of the reads and the copies that this test sends.
#[tokio::test]
async fn later_copies_need_no_read() {
    let (items, mut chain) = testkit::rows();
    let (tally, metrics) = (stages::Tally::default(), AdmitMetrics::default());
    let admission = Admission {
        tally: tally.clone(),
        metrics: metrics.clone(),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    let (a, b) = (RelayId(1), RelayId(2));
    let events = synthetic(2);
    let (stored, new) = (&events[0], &events[1]);
    for (n, relay) in [(1, a), (2, b)] {
        assert!(
            s.report(open(n, relay, Method::Req, "{}", 1_000))
                .await
                .is_ok()
        );
    }
    assert!(
        s.report(copy(stored, a, 1, Method::Req, 1_100))
            .await
            .is_ok()
    );
    assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
    for (e, n, relay) in [(stored, 2, b), (new, 1, a), (new, 2, b)] {
        assert!(
            s.report(copy(e, relay, n, Method::Req, 1_200))
                .await
                .is_ok()
        );
    }
    assert_eq!(ids_of(&s.asked), [stored.id]);
    assert_eq!(ids_of(&s.queue), [stored.id, new.id, new.id]);

    let found = answer(&s, &[stored]);
    assert!(s.answered((found, Vec::new())).await.is_ok());
    assert_eq!(
        ids_of(&s.queue),
        [new.id, new.id],
        "the map knows `stored` now"
    );
    assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
    assert_eq!(ids_of(&s.asked), [new.id, new.id]);
    let found = answer(&s, &[stored]);
    assert!(s.answered((found, Vec::new())).await.is_ok());

    let c = tally.collect(now_ms(), &stages::Reading::default());
    assert_eq!(c.ingest.dedupe_hit_share, 2.0 / 3.0);
    assert_eq!(
        (verdicts(&metrics, "known"), verdicts(&metrics, "new")),
        (3, 1)
    );
    let mut copies = 0;
    while let Some(item) = chain.try_recv() {
        copies += usize::from(matches!(item, Item::Copy(..)));
    }
    assert_eq!(copies, 4);
}

// Property: the seen-on-no-other share of a relay counts each copy that another relay gives of its new bodies through
// the stage, also a copy that the filter of its session did not ask for, an id of a NIP-77 need list whose body is
// known, and an id that another relay announced before the body came. Relay A makes 4 bodies new by live; B sends the
// first outside the kinds of its live session, the NIP-77 session of C names the second in its need list after its body
// came and the third before, and D, whose session is over, announced the fourth: A is then alone on none of them. Each
// step changes A's share by one body, in the 24 h and in the 7 days, so a path that does not count gives another share.
// Hostile: the copies that the stage drops or does not fetch. Source of truth: docs/spec/flow.md#seen-on-no-other ("no
// other relay gave a copy", by any method), a sample of every id with a floor of 1 and the copies that this test sends.
#[tokio::test]
async fn no_other_counts_dropped_and_needed_copies() {
    let (items, _chain) = testkit::rows();
    let every = super::super::flow::Sample { every: 1, floor: 1 };
    let shares = Shares::new(every, every);
    let (a, b, c, d) = (RelayId(1), RelayId(2), RelayId(3), RelayId(4));
    let now = now_ms();
    let events = synthetic_at(4, u64::try_from(now / 1_000).unwrap() - 3_600);
    let [dropped, needed, waits, over] = &events[..] else {
        unreachable!()
    };
    let rows = [(waits.id, c), (over.id, d)];
    let (hub, _toward, _checks) = Hub::new();
    hub.run(SessionId(3), c, Some(Sums::default()));
    let admission = Admission {
        shares: shares.clone(),
        announcers: Arc::new(move |ids: Vec<EventId>, _| {
            Box::pin(async move {
                let announced = rows.into_iter().filter(|(id, _)| ids.contains(id));
                (announced.collect(), Vec::new())
            })
        }),
        hub: Some(hub),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    let other_kind = dropped.kind.0 + 1;
    for (n, relay, method, filter) in [
        (1, a, Method::Live, "{}".to_owned()),
        (2, b, Method::Live, format!(r#"{{"kinds":[{other_kind}]}}"#)),
        (3, c, Method::Neg, "{}".to_owned()),
    ] {
        assert!(s.report(open(n, relay, method, &filter, now)).await.is_ok());
    }
    let need = |id| need_list(3, &[id]);
    assert!(s.report(need(waits.id)).await.is_ok());
    assert!(s.line_out().await.is_ok());
    for e in &events {
        assert!(s.report(copy(e, a, 1, Method::Live, now)).await.is_ok());
    }
    // The rows of the bodies that came.
    assert!(s.line_out().await.is_ok());
    // The share of A in the 24 h and in the 7 days.
    let of_a = || {
        [shares.of(now_ms()), shares.week(now_ms())]
            .map(|s| s.unwrap().get(&a).copied().unwrap_or(0.0))
    };
    assert_eq!(of_a(), [0.75; 2], "the need list of C before the body came");

    assert!(
        s.report(copy(dropped, b, 2, Method::Live, now))
            .await
            .is_ok()
    );
    assert_eq!(verdicts(&s.metrics, OUT_OF_FILTER), 1);
    assert_eq!(of_a(), [0.5; 2], "the copy out of B's filter");

    assert!(s.report(need(needed.id)).await.is_ok());
    assert!(s.line_out().await.is_ok());
    assert_eq!(of_a(), [0.25; 2], "the need list of C after the body came");

    // The sighting of C waits for the end of its session and its copy counts once; the one of D goes now.
    for (e, share, sighted) in [(waits, 0.25, 0), (over, 0.0, 1)] {
        let body = Body {
            id: e.id,
            server: Some(a),
            at_ms: now,
            refetch: false,
        };
        let delivery = s.delivery(vec![body]).unwrap();
        let items = s.bodies(delivery, (rows.to_vec(), Vec::new()));
        assert_eq!(of_a(), [share; 2], "the body that another relay announced");
        let sightings = items.iter().filter(|i| matches!(i, Item::Announced { .. }));
        assert_eq!(sightings.count(), sighted);
    }
}

// Property: the permit of a copy holds the bytes that the actor took for it until its item leaves the chain: while the
// copy waits for the known read, and while its item waits for its epoch, the pool counts its bytes, and the item
// carries the permit that the actor took, whole. A copy of a known id goes to the chain at once, one of history that
// the map does not know after its answer. Restricted: a pool that counts each byte. Source of truth:
// docs/spec/flow.md#permits (the permit of a copy goes to the chain with it and holds its bytes until its epoch is
// acknowledged), the bytes that this test takes.
#[tokio::test]
async fn permit_goes_whole_to_the_chain() {
    let (items, mut chain) = testkit::rows();
    let admission = bare();
    let map = Arc::clone(&admission.map);
    let mut s = Stage::new(items, admission);
    let events = synthetic(2);
    let (known_id, new) = (&events[0], &events[1]);
    known(&map, std::slice::from_ref(known_id));
    let a = RelayId(1);
    assert!(s.report(open(1, a, Method::Req, "{}", 1_000)).await.is_ok());
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    pool.credit().set(1 << 20);
    let bytes = |e: &Event| u64::try_from(e.to_json().len()).unwrap();
    for e in [known_id, new] {
        let permit = pool.try_take(PoolKind::History, bytes(e)).unwrap();
        assert!(
            s.report(copy_with(e, a, 1, Method::Req, 1_100, permit))
                .await
                .is_ok()
        );
    }
    // The next item of the chain that holds a copy, with the bytes of its permit.
    let next_copy = |chain: &mut testkit::Sent| loop {
        if let Item::Copy(c, _, permit) = chain.try_recv().unwrap() {
            return (c.event().id, permit);
        }
    };
    let total = bytes(known_id) + bytes(new);
    assert_eq!(
        pool.in_use(PoolKind::History),
        total,
        "one item waits, one copy waits for its answer"
    );
    let (id, permit) = next_copy(&mut chain);
    assert_eq!((id, permit.bytes()), (known_id.id, bytes(known_id)));
    drop(permit);
    assert_eq!(pool.in_use(PoolKind::History), bytes(new));

    assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
    assert!(s.answered(Default::default()).await.is_ok());
    assert_eq!(pool.in_use(PoolKind::History), bytes(new), "its item waits");
    let (id, permit) = next_copy(&mut chain);
    assert_eq!((id, permit.bytes()), (new.id, bytes(new)));
    drop(permit);
    assert_eq!(pool.in_use(PoolKind::History), 0);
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
        rejected: BTreeMap::new(),
        violation: false,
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

// Property (#2046): the rejects of a body fetch count once each: in `bb_collect_admitted_total`, in the day of the
// relay that served them, and in the final row of the NIP-77 session that asked, beside the rejects of the session
// itself, which count in the day of its own relay. A's NEG session asks a body of B: B's answer has 2 bad
// signatures, a body too large for its kind 1 and a copy of an id not asked; the session read 1 bad id itself. A
// fetch of C for a session that no open row holds (the sweep, or a row already sent) counts in the metric and the
// day only. Source of truth: docs/spec/collect.md#verification ("Where counters go"; `out_of_filter` is dropped,
// not an error, so it is no count of the day), the reports that this test sends, the record read as the admin
// user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_rejects_counted_once() {
    let db = TempDb::new().await;
    let (a, b, c) = (
        relay(&db, "wss://a.example").await,
        relay(&db, "wss://b.example").await,
        relay(&db, "wss://c.example").await,
    );
    let run = Run::start(&db, 8, None, Vec::new()).await;
    let board = run.board.clone();
    let counts = |of: &[(&str, u32)]| -> BTreeMap<String, u32> {
        of.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
    };
    let fetch = |session: u64, relay: RelayId, rejected: BTreeMap<String, u32>| Report::Fetched {
        session: SessionId(session),
        relay,
        missed: Vec::new(),
        unsent: Vec::new(),
        refused: false,
        budget: false,
        rejected,
        violation: false,
    };
    let before = now_ms();
    run.send(open(5, a, Method::Neg, "{}", before)).await;
    let from_b = counts(&[("bad_sig", 2), ("too_large:1", 1), (OUT_OF_FILTER, 1)]);
    run.send(fetch(5, b, from_b)).await;
    let own = counts(&[("bad_id", 1)]);
    run.send(end_with(5, a, Method::Neg, (before, before), 0, own))
        .await;
    run.send(fetch(6, c, counts(&[("bad_sig", 1)]))).await;
    let (stage, chain, metrics) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();
    let after = now_ms();

    let rows: Vec<(u64, String)> = db
        .clickhouse()
        .query(
            "SELECT id, arrayStringConcat(arraySort(arrayMap((k, n) -> concat(k, '=', toString(n)), \
             mapKeys(rejected), mapValues(rejected))), ',') FROM sessions FINAL WHERE status != 'open' ORDER BY id",
        )
        .fetch_all()
        .await
        .unwrap();
    let row = "bad_id=1,bad_sig=2,out_of_filter=1,too_large:1=1";
    assert_eq!(rows, [(5, row.to_owned())]);
    for (result, n) in [
        ("bad_sig", 3),
        ("too_large", 1),
        (OUT_OF_FILTER, 1),
        ("bad_id", 1),
    ] {
        assert_eq!(verdicts(&metrics, result), n, "{result}");
    }
    let day = |of: &[(&str, u64)]| -> BTreeMap<String, u64> {
        of.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
    };
    let want = HashMap::from([
        (a, day(&[("bad_id", 1)])),
        (b, day(&[("bad_sig", 2), ("too_large:1", 1)])),
        (c, day(&[("bad_sig", 1)])),
    ]);
    assert_eq!(board.invalid_between(before, after), want);
}

// Property: a session has an entry in the stage from its open row to its final row, and no longer. A body of its fetch
// that comes after the final row makes one again, which the end of that body request takes; so does a body of the sweep,
// which has no row. The rows of both bodies go, so nobody asks their ids again. Race: a hold of the memory ends the
// session with its request in flight (docs/spec/flow.md#history-memory). Source of truth: the reports that this test sends, in the order of the actor.
#[tokio::test]
async fn late_body_leaves_no_session() {
    let (map, a) = (SharedMap::default(), RelayId(1));
    let (mut s, _chain, hub, _toward) = hub_stage(&map, Vec::new());
    let bodies = synthetic(3);
    let fetched = |session| Report::Fetched {
        session: SessionId(session),
        relay: a,
        missed: Vec::new(),
        unsent: Vec::new(),
        refused: false,
        budget: false,
        rejected: BTreeMap::new(),
        violation: false,
    };
    let body = |i: usize, session| copy(&bodies[i], a, session, Method::Req, now_ms());
    neg_session(&mut s, &hub, 5, a).await;
    assert!(s.report(body(0, 5)).await.is_ok());
    assert!(s.report(fetched(5)).await.is_ok());
    assert!(s.sessions.contains_key(&SessionId(5)), "its row is open");
    assert!(
        s.next_read(true).await.is_ok_and(|r| r.is_some())
            && s.answered(Default::default()).await.is_ok()
    );
    hub.end(SessionId(5));
    let end = neg_end(5, a, Status::NoCredit);
    let Report::SessionEnd(e) = &end else {
        panic!("no end");
    };
    let after = e.ended_ms;
    assert!(s.report(end).await.is_ok());
    assert!(s.advance(after).await.is_ok());
    assert!(s.sessions.is_empty(), "its final row went");
    hub.sweep(SessionId(6));
    for (i, session) in [(1, 5), (2, 6)] {
        assert!(s.report(body(i, session)).await.is_ok());
        assert!(s.sessions.contains_key(&SessionId(session)));
        assert!(s.report(fetched(session)).await.is_ok());
        assert!(s.sessions.is_empty(), "session {session}");
        // It still waits for the known read, in no map.
        let id = bodies[i].id;
        assert_eq!(hub.leaving(&[id]), HashSet::from([id]), "{session}");
    }
}

// Property: an id whose body is stored but which the map of this run does not know (a restart) is known by a read of
// the record, that of the chain for a live copy and the known read for one of a recovery `req`, run as the user
// `collect`: the copy writes a sighting and no second body.
// Source of truth: docs/spec/collect.md#dedupe-map ("A found id is a known copy"), the grants of the user
// `collect` (docs/spec/code.md#roles), and `count()` of `events` without FINAL, which shows a repeated body row
// before any merge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stored_id_is_known_after_restart() {
    let db = TempDb::new().await;
    let e = &synthetic(1)[0];
    let copies = [
        ("a", Method::Live, "new"),
        ("b", Method::Live, "known"),
        ("c", Method::Req, "known"),
    ];
    for (session, (name, method, result)) in (4..).zip(copies) {
        let relay = relay(&db, &format!("wss://{name}.example")).await;
        let mut run = Run::start(&db, 8, None, Vec::new()).await;
        let now = now_ms();
        run.send(open(session, relay, method, "{}", now)).await;
        run.send(copy(e, relay, session, method, now)).await;
        let metrics = run.metrics.clone();
        run.until("the verdict", async || verdicts(&metrics, result) == 1)
            .await;
        run.send(end(session, now, now + 1)).await;
        let (stage, chain, _) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
    }
    assert_eq!(count(&db, "SELECT count() FROM events").await, 1);
    assert_eq!(sightings_of(&db, e).await, 3);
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
        let resolver = Resolver::of_test(&names.join(",")).unwrap();
        let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
        let shared = Shared {
            guard: Guard::default(),
            resolver: Arc::new(resolver),
            table: Table::new(Arc::clone(&clock), &NetMetrics::default()),
            clock,
            ids: Arc::new(Counter::default()),
            limits: Limits::start(MAX_EVENT_SIZE),
            lists: bigbrotr_net::neg::ListRoom::of_rest(1 << 30),
            policy: Arc::new(policy),
            live_lists: None,
            fingerprints: fingerprints(&run.map),
            verify: bigbrotr_net::verify::Verify::per_core(),
            bandwidth: None,
            samples: false,
            evidence: false,
            asks: Default::default(),
            auth: None,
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
        let stored = actor::Stored {
            gap_from_ms,
            ..actor::Stored::default()
        };
        self.handles.push(actor::spawn(
            id,
            canonical(&url).unwrap(),
            stored,
            self.shared.clone(),
            self.pool.clone(),
            one_sink(self.sink.clone()),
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
    let Report::Copy { copy: known, .. } = copy(&events[0], RelayId(1), 1, Method::Live, 0) else {
        panic!("no copy");
    };
    assert_eq!(write_map(&map).enter(&known, 1), Seen::New);
    let id = known.event().id;
    assert_eq!(lookup(&id), Some(known.fingerprint()));
    let held = write_map(&map);
    assert_eq!(lookup(&id), None);
    drop(held);
    assert_eq!(lookup(&id), Some(known.fingerprint()));
    assert_eq!(lookup(&events[1].id), None);
    let skipped = as_kind(&events[2], 20_001);
    assert!(write_map(&map).skip(&skipped));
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
    // The stage counts a copy as new at the acknowledgement of its epoch, after its rows are there.
    let counts = run.metrics.clone();
    run.until("every kept copy is a counted sighting", || async {
        verdicts(&counts, "new") == kept
            && count(&db, "SELECT count() FROM sightings").await == kept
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
    // A verdict that waits for the record is counted at an acknowledgement, which the stop of the stage does not wait for.
    let metrics = run.metrics.clone();
    run.until("both bodies are counted as new", || async {
        verdicts(&metrics, "new") == 2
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
// copy in `bb_collect_admitted_total`; no copy leaves a row. Two relays, two kinds.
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

// Property: the need list of a NIP-77 piece splits by the dedupe map and the record. An id whose body is stored
// (the map lacks it: `sightings` tells it, as the user `collect`) or in an epoch not yet acknowledged is one `KnownId`
// held by its session, with
// the `created_at` and kind of its body; a skipped id is present and gets nothing; every other id is one `wanted`
// row of the session's relay, also when the list names it twice, written by the line and not by the report.
// No `neg` sighting goes to the chain before the session's samples: the need sample asks the held ids, and its
// `ok` end gives each its `neg` sighting, at the end of the session.
// Source of truth: docs/spec/collect.md#nip77 ("need", "Announced is not served"), #dedupe-map (a skipped id: no
// `neg` sighting, no wanted row), docs/spec/code.md#interfaces (`KnownId`), the `wanted` rows read back, and the
// ids this test sends.
#[tokio::test]
async fn need_split() {
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let now = now_ms();
    let events = synthetic(4);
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
    // No chain takes the rows: the epoch of `fresh` is never acknowledged. Its live copy waits for no read, so the map
    // knows it before the next report.
    let (items, mut rows) = testkit::rows();
    let written = Arc::new(AtomicU64::new(0));
    let (write, announcers) = wanted_of(db.store_as("collect").await);
    let ended = Arc::clone(&written);
    let want: Want = Arc::new(move |relay, ids| {
        let (write, ended) = (Arc::clone(&write), Arc::clone(&ended));
        Box::pin(async move {
            let added = write(relay, ids).await;
            ended.fetch_add(1, Ordering::SeqCst);
            added
        })
    });
    let (read, listed) = reads_at_start(db.store_as("collect").await);
    let mut s = Stage::new(
        items,
        Admission {
            read,
            listed,
            want,
            announcers,
            bounds: Bounds::default(),
            metrics: AdmitMetrics::default(),
            queue_max: 0,
            map: Arc::default(),
            hub: None,
            refused: None,
            board: Board::default(),
            shares: Shares::default(),
            tally: stages::Tally::default(),
            evidence: None,
            provenance: true,
            clock: Arc::new(chain::Wall),
            cold: both_lanes(),
        },
    );
    let skipped = as_kind(&events[2], 20_001);
    assert!(write_map(&s.map).skip(&skipped));
    let (unknown, made_up) = (events[3].id, EventId([7; 32]));
    let reports = [
        open(2, a, Method::Live, "{}", now),
        copy(fresh, a, 2, Method::Live, now),
        open(3, a, Method::Neg, "{}", now),
    ];
    for r in reports {
        assert!(s.report(r).await.is_ok());
    }
    let ids = [stored.id, unknown, fresh.id, skipped.id, made_up, unknown];
    assert!(s.report(need_list(3, &ids)).await.is_ok());
    assert_eq!(written.load(Ordering::SeqCst), 0, "no report waits");
    assert!(s.line_out().await.is_ok());
    assert_eq!(written.load(Ordering::SeqCst), 1, "one write");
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
    // No `neg` sighting before the samples: the need sample asks the held ids.
    let (reply, given) = oneshot::channel();
    let samples = Report::Samples {
        session: SessionId(3),
        window: ALL,
        cut: false,
        reply,
    };
    assert!(s.report(samples).await.is_ok());
    let mut need = given.await.unwrap().need;
    need.sort_unstable();
    let mut held = vec![stored.id, fresh.id];
    held.sort_unstable();
    assert_eq!(need, held);
    let mut sent = Vec::new();
    while let Some(item) = rows.try_recv() {
        sent.push(item);
    }
    assert!(
        !sent.iter().any(|i| matches!(i, Item::Announced { .. })),
        "{sent:?}"
    );
    // The session ends `ok`: its samples passed, and each held id is a `neg` sighting of its relay.
    let ended = end_with(3, a, Method::Neg, (now, now + 1), 0, BTreeMap::new());
    assert!(s.report(ended).await.is_ok());
    drop(s);
    while let Some(item) = rows.recv().await {
        sent.push(item);
    }
    let announced: BTreeSet<(EventId, u64, Kind, RelayId, i64)> = sent
        .iter()
        .filter_map(|i| match i {
            Item::Announced {
                id, relay, recv_ms, ..
            } => Some((id.id(), id.created_at(), id.kind(), *relay, *recv_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(
        announced,
        BTreeSet::from([
            (stored.id, stored.created_at, stored.kind, a, now + 1),
            (fresh.id, fresh.created_at, fresh.kind, a, now + 1)
        ])
    );
    // No read checked the body of the live copy: the chain does.
    assert!(
        sent.iter()
            .any(|i| matches!(i, Item::Copy(c, Seen::Unsure, _) if c.event().id == fresh.id))
    );
}

// Property: a live copy that no read checked (`Unsure`) and the body that a refetch brings of the same id, whose stored
// row is `lean`, are one row of their epoch, in either order: `full`, with the first insert day, so no new event. The
// chain still counts it as a body that repeats a stored one, and it counts as one late richer row of its kind. An
// `Unsure` copy that comes alone gives the same row and the same counts. Race: the live copy of the first event comes
// between the read of the refetch and its answer, that of the second after it. Source of truth:
// docs/spec/collect.md#dedupe-map ("A live copy that the map does not know"), docs/spec/collect.md#refetch,
// docs/spec/data.md ("`ins` of a stored id"), docs/spec/statistics.md#level-raise (rule 4), and the rows by SQL.
#[tokio::test]
async fn an_unsure_copy_beside_a_raise() {
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let (now, events) = (now_ms(), synthetic(3));
    let first = now - 5 * 86_400_000;
    let mut writer = db.writer().await;
    let mut epoch = testkit::epoch(1);
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    for e in &events {
        let r = Received {
            relay: a,
            session: SessionId(1),
            method: Method::Req,
            raw: e.to_json().into(),
            recv_ms: first,
            permit: pool.try_take(PoolKind::Live, 1).unwrap(),
        };
        let lean = KindPolicy::all(Level::Lean);
        epoch.push(
            admit(&r, &lean, MAX_EVENT_SIZE, |_| None).unwrap(),
            Seen::New,
        );
    }
    testkit::seal(&mut epoch, first, first);
    writer.commit(&epoch).await.unwrap();
    db.postgres()
        .batch_execute(
            "INSERT INTO level_raise (tbl, kind, raised, state, rebuilt_at) \
             SELECT 'facet_month', k, now(), 'done', now() FROM generate_series(0, 65535) AS k",
        )
        .await
        .unwrap();

    let (items, mut rows) = testkit::rows();
    let (hub, _toward, _) = Hub::new();
    let (want, announcers) = wanted_of(db.store_as("collect").await);
    let (read, listed) = reads_at_start(db.store_as("collect").await);
    let mut s = Stage::new(
        items,
        Admission {
            read,
            listed,
            want,
            announcers,
            bounds: Bounds::default(),
            metrics: AdmitMetrics::default(),
            queue_max: 2,
            map: Arc::default(),
            hub: Some(hub.clone()),
            refused: None,
            board: Board::default(),
            shares: Shares::default(),
            tally: stages::Tally::default(),
            evidence: None,
            provenance: true,
            clock: Arc::new(chain::Wall),
            cold: both_lanes(),
        },
    );
    hub.refetch(SessionId(3));
    for r in [
        open(2, a, Method::Live, "{}", now),
        open(3, a, Method::Req, "{}", now),
        copy(&events[0], a, 3, Method::Req, now),
        copy(&events[1], a, 3, Method::Req, now),
    ] {
        assert!(s.report(r).await.is_ok());
    }
    let answer = s.next_read(true).await.ok().flatten().unwrap().await;
    let live = |e| copy(e, a, 2, Method::Live, now);
    assert!(s.report(live(&events[0])).await.is_ok());
    assert!(s.answered(answer).await.is_ok());
    assert!(s.report(live(&events[1])).await.is_ok());
    assert!(s.report(live(&events[2])).await.is_ok());
    drop(s);

    let mut epoch = testkit::epoch(2);
    let mut sent = Vec::new();
    while let Some(item) = rows.recv().await {
        match item {
            Item::Copy(c, seen, _) => {
                sent.push((c.event().id, seen == Seen::Unsure));
                epoch.push(c, seen);
            }
            Item::Raised(c, ins, _) => {
                sent.push((c.event().id, false));
                epoch.push_stored(c, ins);
            }
            _ => {}
        }
    }
    let [x, y, z] = [events[0].id, events[1].id, events[2].id];
    assert_eq!(
        sent,
        [(x, true), (x, false), (y, false), (y, true), (z, true)]
    );
    testkit::seal(&mut epoch, now, now);
    assert_eq!(writer.commit(&epoch).await.unwrap().unsure.repeated, 3);
    let full = "SELECT count() FROM events FINAL WHERE level = 'full' AND content != ''";
    assert_eq!(count(&db, full).await, 3);
    assert_eq!(count(&db, "SELECT count() FROM events FINAL").await, 3);
    let kept = format!("{full} AND ins = {}", first / 86_400_000);
    assert_eq!(count(&db, &kept).await, 3);
    let late = "SELECT sum(late)::bigint FROM level_raise";
    let late: i64 = db.postgres().query_one(late, &[]).await.unwrap().get(0);
    assert_eq!(late, 3);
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
    run.send(need_list(4, &ids)).await;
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

mod dedupe;
mod line;
mod live;
