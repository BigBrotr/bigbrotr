#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::url::canonical;
use bigbrotr_core::verify::{Check, admit};
use bigbrotr_core::{Kind, KindPolicy, Level, Received, Window};
use bigbrotr_net::actor::{self, IdOutcome, Ids, Limits, Shared, Stop};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::Guard;
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic, synthetic_at};
use bigbrotr_replay::{Config, Hostile, Rate, Server};
use bigbrotr_store::chain;
use bigbrotr_store::testkit::{self, Manual, TempDb};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use super::super::metrics::Verdict;
use super::super::scheduler::samples::Known;
use super::super::{Resolver, load_map};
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
/// own: in the bytes that the stage holds, each copy counts 1.
fn copy(e: &Event, relay: RelayId, session: u64, method: Method, recv_ms: i64) -> Report {
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    let permit = pool.try_take(PoolKind::Live, 1).unwrap();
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
    actor: mpsc::Sender<Report>,
    stopping: oneshot::Sender<()>,
    stage: JoinHandle<()>,
    chain: JoinHandle<Result<(), bigbrotr_store::Error>>,
    acks: watch::Receiver<Option<Ack>>,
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
        let store = Arc::new(db.store_as("collect").await);
        let role_read = read_of(Arc::clone(&store));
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
        let (actor, reports) = mpsc::channel(64);
        for r in first {
            actor.send(r).await.unwrap();
        }
        let (items, items_rx) = mpsc::channel(64);
        let (acks_tx, acks) = watch::channel(None);
        let writer = db.writer().await;
        let cold = writer.cold();
        let chain = tokio::spawn(chain::run(items_rx, writer, acks_tx));
        let metrics = AdmitMetrics::default();
        let tally = stages::Tally::new(clock.now_ms(), "all", 0, String::new());
        let board = Board::default();
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(stage(
            reports,
            actor.clone(),
            items,
            acks.clone(),
            Admission {
                read,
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
// row or its sighting, never neither. The cursor move that the runner attaches to the final row goes after that row, so
// no cursor is in an epoch before the row that proves it. A body that the map does not hold has no sighting in the
// chain: its rows stay. The announcers are the `wanted` rows when the body came, so a row written after the runner
// asked for the body counts too. Source of truth: docs/spec/collect.md#nip77 ("When a body arrives"),
// docs/spec/flow.md#move-order (a cursor move follows its final row), and the items this test reads off the chain's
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
    let (items, mut chain) = mpsc::channel(64);
    let (_acks, acks_rx) = watch::channel(None);
    let (stopping, stopping_rx) = oneshot::channel();
    let map: SharedMap = Arc::default();
    let events = synthetic(2);
    let Report::Copy { copy: known, .. } = copy(&events[0], RelayId(2), 7, Method::Req, 0) else {
        panic!("no copy");
    };
    write_map(&map).enter(&known, 1, Hold::Arrival);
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
        reports,
        actor.clone(),
        items,
        acks_rx,
        Admission {
            read: Arc::new(|_, _| Box::pin(async { Default::default() })),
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
            cold: watch::channel(ColdBytes::default()).1,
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
    let at = CursorMove {
        relay: a,
        stream: Stream::History,
        pos: Change::Set(5),
        pinned: Change::Keep,
        wanted: Vec::new(),
    };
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
    hub.end(SessionId(7), vec![at.clone()]);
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
            Item::Cursor(m) => Some(format!(
                "move {} {:?} {:?}",
                m.relay.0,
                m.pos,
                m.wanted
                    .iter()
                    .map(|id| hex::encode(id.0))
                    .collect::<Vec<_>>()
            )),
            Item::Copy(c, ..) | Item::Raised(c, ..) => Some(format!(
                "copy {} {}",
                c.relay().0,
                hex::encode(c.event().id.0)
            )),
            Item::Session(r, _) if r.status == Status::Open => None,
            Item::Session(r, _) => Some(format!("row {}", r.id.0)),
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
        format!("move 1 Keep [\"{x}\"]"),
        format!("move 2 Keep [\"{x}\"]"),
        format!("move 3 Keep [\"{x}\"]"),
        "row 7".to_owned(),
        "move 1 Set(5) []".to_owned(),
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
) -> (
    Stage,
    mpsc::Receiver<Item>,
    Hub,
    mpsc::UnboundedReceiver<Toward>,
) {
    hub_stage_read(map, relays, |_| {})
}

/// `hub_stage`, whose read of the announcers runs `at_read` on the hub before it returns its rows: what the runner
/// does while the stage waits for that read.
fn hub_stage_read(
    map: &SharedMap,
    relays: Vec<RelayId>,
    at_read: impl Fn(&Hub) + Send + Sync + 'static,
) -> (
    Stage,
    mpsc::Receiver<Item>,
    Hub,
    mpsc::UnboundedReceiver<Toward>,
) {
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
    let (items, chain) = mpsc::channel(64);
    let s = Stage::new(
        items,
        Admission {
            read: Arc::new(|_, _| Box::pin(async { Default::default() })),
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
            cold: watch::channel(ColdBytes::default()).1,
        },
    );
    (s, chain, hub, toward)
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

/// The need list of the NEG session `n`: `ids`, whose bodies the map does not hold yet.
async fn need_of(s: &mut Stage, n: u64, ids: &[EventId]) {
    assert!(s.report(need_list(n, ids)).await.is_ok());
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
    s.rows(bodies, Vec::new());
    assert!(s.line_out().await.is_ok());
}

/// The sightings and deletes that went to the chain, with each id as its place in `events`: `neg R n` and
/// `move R [n, ..]`.
fn seen(chain: &mut mpsc::Receiver<Item>, events: &[Event]) -> Vec<String> {
    let name = |id: &EventId| events.iter().position(|e| e.id == *id).unwrap();
    let mut out = Vec::new();
    while let Ok(item) = chain.try_recv() {
        out.push(item);
    }
    out.iter()
        .filter_map(|i| match i {
            Item::Announced { id, relay, .. } => {
                Some(format!("neg {} {}", relay.0, name(&id.id())))
            }
            Item::Cursor(m) => Some(format!(
                "move {} {:?}",
                m.relay.0,
                m.wanted.iter().map(name).collect::<Vec<_>>()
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
        write_map(map).enter(&c, 1, Hold::Arrival);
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
    hub.end(SessionId(8), Vec::new());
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

// Property: a body keeps the name that its sightings need although the map drops its id: the stage takes the names of
// the bodies that wait for a batch before the map drops ids, and those of a batch before the read of its announcers. So
// no window stays open for its bodies, and each still gives its announcer the sighting. Race: the tick that drops both
// ids while their batch waits; the map loses them while PostgreSQL is read. Source of truth:
// docs/spec/collect.md#dedupe-map (an id leaves 48 h after its copy); the items this test reads off the chain's
// channel.
#[tokio::test]
async fn bodies_named_before_the_map_drops_them() {
    let events = synthetic(2);
    let map: SharedMap = Arc::default();
    let (a, f) = (RelayId(1), RelayId(3));
    let at_read = {
        let map = Arc::clone(&map);
        move |_: &Hub| *write_map(&map) = Map::default()
    };
    let (mut s, mut chain, hub, _toward) = hub_stage_read(&map, vec![f], at_read);
    neg_session(&mut s, &hub, 7, a).await;
    let now = now_ms();
    for e in &events {
        let Report::Copy { copy: c, .. } = copy(e, a, 7, Method::Req, now) else {
            panic!("no copy");
        };
        write_map(&map).enter(&c, 1, Hold::Arrival);
        assert!(s.report(copy(e, a, 7, Method::Req, now)).await.is_ok());
    }
    write_map(&map).confirm(1);
    assert_eq!(s.line.len(), 0, "the two wait for a batch");
    assert!(s.tick(now + 49 * 3_600_000).await.is_ok());
    let held = |e: &Event| read_map(&map).known_id(&e.id).is_some();
    assert!(!events.iter().any(held), "the map dropped both");
    assert!(s.line_out().await.is_ok());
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
// (docs/spec/collect.md#dedupe-map, fill rule 4), so a need list counts a true skipped id as present and still
// wants the event whose id a relay named under a skipped kind; and a skipped copy that arrives on another socket
// while a NEG session wants its id deletes the rows of its id with no `neg` sighting. Hostile: F names the id of
// the kept event K under kind 7. Race: S2 is wanted by the open session D, and its copy comes on a live socket of
// R before D ends. Source of truth: `Event::computed_id` (NIP-01), the rule of fill rule 4 by hand, and the items
// this test reads off the chain's channel.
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
        while let Ok(item) = chain.try_recv() {
            if let Item::Session(row, _) = item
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
    let (items, mut chain) = mpsc::channel(64);
    let (_acks, acks_rx) = watch::channel(None);
    let (stopping, stopping_rx) = oneshot::channel();
    let stage = tokio::spawn(stage(
        reports,
        actor.clone(),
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
        read: Arc::new(|_, _| Box::pin(async { Default::default() })),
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
        cold: watch::channel(ColdBytes::default()).1,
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
    hub.end(session, Vec::new());
    hub.missing_known(session, 5);
    s.report(end(7, 1_000, 5_000)).await.ok().unwrap();
    let mut rows = || {
        let mut rows = Vec::new();
        while let Ok(item) = chain.try_recv() {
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
                Item::Session(r, _) if r.status != Status::Open => {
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
// covers the first, at the fallback answer that frees the first, and at the drain of a stop. A row of another
// relay does not wait for them. Hostile: the relay answers its gap (a clear) after the session that opened it, and
// its answer ended first. Race: the drain of a stop comes while both rows are held. Source of truth: the report
// order that the test gave (docs/spec/flow.md#move-order, "The two waits"); no row before a W that covers its end
// (docs/spec/collect.md#live).
#[tokio::test]
async fn final_rows_keep_order() {
    let (a, b) = (RelayId(1), RelayId(2));
    let (items, mut chain) = mpsc::channel(64);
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
    let read = s.next_read(true).await.ok().flatten();
    assert!(read.is_some());
    s.answered(Default::default()).await.ok().unwrap();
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
// summary shows the ids in the queue, the bytes of every waiting copy, and the age of the first. The share of repeated
// bodies is exact: over the bodies written it is the rows of `events` above its ids. Source of truth:
// docs/spec/collect.md#dedupe-map ("When the queue is full, history waits. A live copy never waits"; the only source of
// repeated bodies), docs/spec/api.md#res-status (`dedupe_hit_share`), the verdict counter of the stage, the copies this
// test sends, and `events` read by SQL with its merges stopped. Hostile: a live copy of a stored id while the queue is
// full. Race: that live copy and the history copy of the same id that waits for its answer. Restricted: the fallback
// read is held. The stage runs on a clock that the test holds at one instant, and the test reads the summary at that
// instant: the shares of the last minute hold every copy, whatever time the engines take (#2069: on the wall clock, a
// wait of over 60 s between the two live copies and the end left them out of `new_share`).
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
    let (tally, acks) = (run.tally.clone(), run.acks.clone());
    let (stage, chain, metrics) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();

    tally.ack(now, &acks.borrow().unwrap());
    let c = tally.collect(now, &stages::Reading::default());
    let (known, new) = (verdicts(&metrics, "known"), verdicts(&metrics, "new"));
    assert_eq!((known, new), (2, 4));
    assert_eq!(tally.copies(), known + new);
    // The map has no proven range: no new body lay in one.
    assert_eq!(c.stages.dedupe.unproven_share, Some(1.0));
    // Of the two copies of known ids, the map answered one (l1) with no read.
    assert_eq!(c.ingest.dedupe_hit_share, 0.5);
    assert_eq!(c.stages.admission.new_share, 4.0 / 6.0);
    assert_eq!(
        (c.stages.dedupe.fallback, c.stages.admission.queue_bytes),
        (0, 0)
    );
    // Two of the four bodies went unchecked; one of them repeats a stored body.
    let repeated = count(&db, "SELECT toUInt64(count() - uniqExact(id)) FROM events").await;
    assert_eq!(repeated, 1);
    assert_eq!(c.ingest.repeated_bodies_share * 4.0, 1.0);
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

/// The ids of the copies of `pending`, in order.
fn ids_of(pending: &[Pending]) -> Vec<EventId> {
    pending.iter().map(|p| p.copy.event().id).collect()
}

/// The fallback answer of the read in flight of `s`: the keys of it whose event is in `stored`.
fn answer(s: &Stage, stored: &[&Event]) -> Vec<Found> {
    s.asked
        .iter()
        .filter(|p| stored.iter().any(|e| e.id == p.copy.event().id))
        .map(|p| Found {
            key: Key::of(p.copy.event()),
            ins: 1,
        })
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
    let (items, mut chain) = mpsc::channel(64);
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
    while let Ok(item) = chain.try_recv() {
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
    let (items, _chain) = mpsc::channel(64);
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
    for e in &events {
        assert!(s.report(copy(e, a, 1, Method::Live, now)).await.is_ok());
    }
    assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
    assert!(s.answered(Default::default()).await.is_ok());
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
    assert_eq!(of_a(), [0.25; 2], "the need list of C after the body came");

    // The sighting of C waits for the end of its session and its copy counts once; the one of D goes now.
    for (e, share, sighted) in [(waits, 0.25, 0), (over, 0.0, 1)] {
        let body = Body {
            id: e.id,
            server: Some(a),
            at_ms: now,
            refetch: false,
        };
        let delivery = s.delivery(vec![body], Vec::new()).unwrap();
        let items = s.bodies(delivery, (rows.to_vec(), Vec::new()));
        assert_eq!(of_a(), [share; 2], "the body that another relay announced");
        let sightings = items.iter().filter(|i| matches!(i, Item::Announced { .. }));
        assert_eq!(sightings.count(), sighted);
    }
}

// Property: the permit of a copy holds the bytes that the actor took for it until its item leaves the chain: while the
// copy waits for its fallback answer, and while its item waits for its epoch, the live pool counts its bytes, and the
// item carries the permit that the actor took, whole. A copy of a known id goes to the chain at once, a new one after
// its answer. Restricted: a pool that counts each byte. Source of truth: docs/spec/flow.md#permits (the permit of a
// copy goes to the chain with it and holds its bytes until its epoch is acknowledged), the bytes that this test takes.
#[tokio::test]
async fn permit_goes_whole_to_the_chain() {
    let (items, mut chain) = mpsc::channel(64);
    let admission = bare();
    let map = Arc::clone(&admission.map);
    let mut s = Stage::new(items, admission);
    let events = synthetic(2);
    let (known_id, new) = (&events[0], &events[1]);
    known(&map, std::slice::from_ref(known_id));
    let a = RelayId(1);
    assert!(
        s.report(open(1, a, Method::Live, "{}", 1_000))
            .await
            .is_ok()
    );
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    let bytes = |e: &Event| u64::try_from(e.to_json().len()).unwrap();
    for e in [known_id, new] {
        let permit = pool.try_take(PoolKind::Live, bytes(e)).unwrap();
        assert!(
            s.report(copy_with(e, a, 1, Method::Live, 1_100, permit))
                .await
                .is_ok()
        );
    }
    // The next item of the chain that holds a copy, with the bytes of its permit.
    let next_copy = |chain: &mut mpsc::Receiver<Item>| loop {
        if let Item::Copy(c, _, permit) = chain.try_recv().unwrap() {
            return (c.event().id, permit);
        }
    };
    let total = bytes(known_id) + bytes(new);
    assert_eq!(
        pool.in_use(PoolKind::Live),
        total,
        "one item waits, one copy waits for its answer"
    );
    let (id, permit) = next_copy(&mut chain);
    assert_eq!((id, permit.bytes()), (known_id.id, bytes(known_id)));
    drop(permit);
    assert_eq!(pool.in_use(PoolKind::Live), bytes(new));

    assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
    assert!(s.answered(Default::default()).await.is_ok());
    assert_eq!(pool.in_use(PoolKind::Live), bytes(new), "its item waits");
    let (id, permit) = next_copy(&mut chain);
    assert_eq!((id, permit.bytes()), (new.id, bytes(new)));
    drop(permit);
    assert_eq!(pool.in_use(PoolKind::Live), 0);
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
    hub.end(SessionId(5), Vec::new());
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
        // It still waits for its fallback read, in no map.
        let id = bodies[i].id;
        assert_eq!(hub.leaving(&[id]), HashSet::from([id]), "{session}");
    }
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
    let Report::Copy { copy: known, .. } = copy(&events[0], RelayId(1), 1, Method::Live, 0) else {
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

// Property: the start load holds the ids of the live range, from 48 h before the start to 48 h after it: an id leaves at
// the first expiry whose clock is more than 48 h past its `created_at`, not before, and an id outside is not loaded. An
// id that the record lacks is new in the range and `Unsure` outside. Source of truth: docs/spec/collect.md#proven-ranges
// ("The live range"); the bodies this test writes and their times.
#[tokio::test]
async fn start_load_holds_the_live_range() {
    const HOUR_S: u64 = 3_600;
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let now = now_ms();
    let now_s = u64::try_from(now / 1_000).unwrap();
    let at = |created_at: u64| synthetic_at(1, created_at).remove(0);
    let (fresh, ahead) = (at(now_s - HOUR_S), at(now_s + 47 * HOUR_S));
    let outside = [at(now_s - 49 * HOUR_S), at(now_s + 49 * HOUR_S)];
    let run = Run::start(&db, 8, None, Vec::new()).await;
    run.send(open(1, a, Method::Live, "{}", now)).await;
    for e in [&fresh, &ahead].into_iter().chain(&outside) {
        run.send(copy(e, a, 1, Method::Live, now)).await;
    }
    run.send(end_with(
        1,
        a,
        Method::Live,
        (now, now + 1),
        4,
        BTreeMap::new(),
    ))
    .await;
    let (stage, chain, _) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();

    let store = db.store_as("collect").await;
    let mut map = load_map(&store, now).await.unwrap();
    assert!(map.known_id(&fresh.id).is_some() && map.known_id(&ahead.id).is_some());
    for e in &outside {
        assert_eq!(map.lookup(&e.id, e.created_at), Seen::Unsure);
    }
    let lacked = EventId([7; 32]);
    assert_eq!(map.lookup(&lacked, fresh.created_at), Seen::New);
    let last = i64::try_from((fresh.created_at + 48 * HOUR_S) * 1_000).unwrap();
    map.expire(last);
    assert!(map.known_id(&fresh.id).is_some(), "48 h old");
    map.expire(last + 1_000);
    assert!(map.known_id(&fresh.id).is_none(), "a second older");
    assert!(map.known_id(&ahead.id).is_some());
    assert_eq!(map.lookup(&fresh.id, fresh.created_at), Seen::Unsure);
}

// Property: the need list of a NIP-77 piece splits by the dedupe map. An id whose body is stored (the start
// loaded it, as the user `collect`) or in an epoch not yet acknowledged is one `KnownId` held by its session, with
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
    let map = load_map(&store, now_ms()).await.unwrap();
    // No chain takes the rows: the epoch of `fresh` is never acknowledged. With no room in the fallback queue its
    // live copy is written at once, so the map knows it before the next report.
    let (items, mut rows) = mpsc::channel(64);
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
    let mut s = Stage::new(
        items,
        Admission {
            read: read_of(Arc::clone(&store)),
            want,
            announcers,
            bounds: Bounds::default(),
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
            cold: watch::channel(ColdBytes::default()).1,
        },
    );
    let skipped = as_kind(&events[2], 20_001);
    assert!(write_map(&s.map).skip(&skipped, now));
    // Beside an import no range is proven, so the live copy needs a read.
    write_map(&s.map).importing(true);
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
    need_of(&mut s, 3, &ids).await;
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
        reply,
    };
    assert!(s.report(samples).await.is_ok());
    let mut need = given.await.unwrap().need;
    need.sort_unstable();
    let mut held = vec![stored.id, fresh.id];
    held.sort_unstable();
    assert_eq!(need, held);
    let mut sent = Vec::new();
    while let Ok(item) = rows.try_recv() {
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
// between the fallback read of the refetch and its answer, that of the second after it. Source of truth:
// docs/spec/collect.md#dedupe-map ("A live copy treated as new"), docs/spec/collect.md#refetch, docs/spec/data.md
// ("`ins` of a stored id"), docs/spec/statistics.md#level-raise (rule 4), and the rows by SQL.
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

    let (items, mut rows) = mpsc::channel(64);
    let (hub, _toward, _) = Hub::new();
    let store = Arc::new(db.store_as("collect").await);
    let (want, announcers) = wanted_of(db.store_as("collect").await);
    let mut s = Stage::new(
        items,
        Admission {
            read: read_of(store),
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
            cold: watch::channel(ColdBytes::default()).1,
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
    // No room in the queue: a live copy is treated as new.
    s.queue_max = 0;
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
    assert_eq!(writer.commit(&epoch).await.unwrap().repeated, 3);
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

mod line;
mod proven;

/// The hold of each copy in the dedupe map by its method and its session (docs/spec/collect.md#dedupe-map, fill
/// rules 1 and 2; #2070).
mod dedupe {
    use bigbrotr_store::dedupe::{Hold, Map, Seen, WindowId, load_live, open_window};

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
        let (hub, toward, _) = Hub::new();
        let run = Run::start_on(
            db,
            8,
            None,
            Vec::new(),
            Arc::new(clock.clone()),
            Some(hub.clone()),
        )
        .await;
        let store = db.store_as("collect").await;
        let opened = open_window(&store, &run.map, (from, to), &[a], true, u64::MAX).await;
        let window = opened.unwrap().window;
        hub.run(SessionId(3), a, None);
        hub.run(SessionId(4), a, Some(Sums::default()));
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
        matches!(
            read_map(map).lookup(&e.id, e.created_at),
            Seen::Known { .. }
        )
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
        let (walked, fetched, live, recovered) = (&events[0], &events[1], &events[2], &events[3]);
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
            mut run,
            clock,
            window,
            ..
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
        // The clock goes on: the next W goes to the chain after the copies, so an epoch that carries it holds them.
        clock.set(now + 2_000);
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
        clock.set(now + 2_000);
        write_map(&run.map).close_window(window);
        let last = expire_until_gone(&mut run, now + 47 * HOUR_MS, &[walked]).await;
        assert_eq!(
            read_map(&run.map).lookup(&walked.id, walked.created_at),
            Seen::Unsure
        );

        clock.set(last);
        hub.run(SessionId(6), b, None);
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

    // dedupe::history_copy_holds_by_window, the tail of a walk (#2070). Property: a copy takes the hold of its
    // session as it was when the copy came. The last copy of a paged walk waits for its fallback answer while the
    // runner ends the session (`Hub::end`, as `finish` does when the end of the actor reaches it): its new id still
    // holds by its window alone, so with no window open it leaves at the first expiry after an acknowledged epoch
    // holds its row, with the clock moved 47 h, not 48 h. Source of truth: docs/spec/collect.md#dedupe-map, fill
    // rule 2; the session that this test names and ends; `events` read by SQL. Race: the end of the session between
    // the copy and its fallback answer, the read held by a gate. Restricted: no window is open. Hostile: the walk
    // is a `req` session on the relay of the live socket.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn walk_tail_holds_by_window() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let tail = &synthetic(1)[0];
        let now = now_ms();
        let clock = Manual::new(now);
        let gate = Arc::new(Semaphore::new(0));
        let (hub, _toward, _) = Hub::new();
        let mut run = Run::start_on(
            &db,
            8,
            Some(Arc::clone(&gate)),
            Vec::new(),
            Arc::new(clock.clone()),
            Some(hub.clone()),
        )
        .await;
        hub.run(SessionId(3), a, None);
        run.send(open(3, a, Method::Req, "{}", now)).await;
        run.send(copy(tail, a, 3, Method::Req, now)).await;
        let queue = run.metrics.fallback_queue.clone();
        run.until("the copy in the held read", || async { queue.get() == 1 })
            .await;
        hub.end(SessionId(3), Vec::new());
        gate.add_permits(16);
        run.until("the body written", || async {
            count(&db, "SELECT count() FROM events").await == 1
        })
        .await;
        clock.set(now + 2_000);
        let last = expire_until_gone(&mut run, now + 47 * HOUR_MS, &[tail]).await;
        assert!(last < now + 48 * HOUR_MS);
        let (stage, chain, _) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
    }

    // Property: a history copy adds no time to its id: one in the live range stays as long as the range holds its second,
    // both ends of the range included, and one outside leaves once its row is written, also one dated past the range, a
    // date that a hostile relay is free to choose. Source of truth: docs/spec/collect.md#dedupe-map ("How long an id
    // stays") and #proven-ranges (from 48 h before now to 48 h after the load), the seconds by hand.
    #[tokio::test]
    async fn live_range_holds_a_history_copy() {
        const DAY_S: u64 = 86_400;
        let db = TempDb::new().await;
        let relay = RelayId(1);
        let map: SharedMap = Arc::default();
        let (mut s, _chain, hub, _toward) = hub_stage(&map, Vec::new());
        let came_s = 1_800_000_000_u64;
        let came = i64::try_from(came_s).unwrap() * 1_000;
        load_live(&db.store_as("collect").await, &map, came)
            .await
            .unwrap();
        let at = |created_at: u64| synthetic_at(1, created_at).remove(0);
        let inside = [at(came_s - 2 * DAY_S), at(came_s + 2 * DAY_S - 1)];
        let outside = [at(came_s - 2 * DAY_S - 1), at(came_s + 2 * DAY_S)];
        let known = |e: &Event| read_map(&map).known_id(&e.id).is_some();
        hub.run(SessionId(3), relay, None);
        s.report(open(3, relay, Method::Req, "{}", came))
            .await
            .ok()
            .unwrap();
        for (e, read) in inside
            .iter()
            .zip([false; 2])
            .chain(outside.iter().zip([true; 2]))
        {
            s.report(copy(e, relay, 3, Method::Req, came))
                .await
                .ok()
                .unwrap();
            // Only a copy outside the range takes a read.
            assert_eq!(s.next_read(true).await.is_ok_and(|r| r.is_some()), read);
            s.answered(Default::default()).await.ok().unwrap();
        }
        s.advance(came + 1_000).await.ok().unwrap();
        s.confirm(came + 1_000);
        write_map(&map).expire(came);
        assert_eq!(inside.each_ref().map(known), [true; 2]);
        assert_eq!(outside.each_ref().map(known), [false; 2]);
        write_map(&map).expire(came + 1_000);
        assert_eq!(inside.each_ref().map(known), [false, true]);
    }

    // dedupe::open_epoch_holds_a_history_copy, at the stage (#2070). Property: the id that a history copy brought, a
    // body of the sweep (a session with no open row), stays in the map until an acknowledged epoch holds its row.
    // An acknowledgement whose W is not above the last W sent before the copy does not confirm it: that epoch was
    // sealed before the chain took the copy, which is in a later epoch, whatever the epoch numbers. Nor does one
    // while the relay of the copy has a cold row received at or before the copy (its `pinned`). The first
    // acknowledgement past both confirms it, and the id leaves at the next expiry; a cold row of the relay received
    // after the copy, or of another relay, does not hold it. Source of truth: the order of the channel of the
    // chain (a W goes after the rows that it covers, docs/spec/flow.md#epoch), the `pinned` rule of
    // docs/spec/flow.md#cold-wait, and docs/spec/collect.md#dedupe-map ("How long an id stays"). Race: the
    // acknowledgement of the epoch that was in flight when the copy came. Hostile: a cold row received in the same
    // millisecond as the copy. Restricted: no window and no engine.
    #[tokio::test]
    async fn ack_confirms_only_written_rows() {
        let (a, b) = (RelayId(1), RelayId(2));
        let (items, _chain) = mpsc::channel(64);
        let (cold_tx, cold) = watch::channel(ColdBytes::default());
        let (hub, _toward, _) = Hub::new();
        hub.sweep(SessionId(3));
        let admission = Admission {
            cold,
            hub: Some(hub),
            ..bare()
        };
        let mut s = Stage::new(items, admission);
        let swept = &synthetic(1)[0];
        // The id is in the map at `t`, after an expiry at `t`: each check is 2 s after the one before.
        let held = |s: &Stage, t: i64| {
            write_map(&s.map).expire(t);
            matches!(
                read_map(&s.map).lookup(&swept.id, swept.created_at),
                Seen::Known { .. }
            )
        };

        s.advance(1_000).await.ok().unwrap();
        s.report(copy(swept, a, 3, Method::Req, 1_500))
            .await
            .ok()
            .unwrap();
        assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
        s.answered(Default::default()).await.ok().unwrap();
        assert!(held(&s, 10_000));
        // The epoch in flight when the copy came, and a later one sealed before the next W.
        s.confirm(1_000);
        assert!(held(&s, 12_000), "an epoch sealed before the copy came");
        s.advance(2_000).await.ok().unwrap();
        cold_tx.send_modify(|c| {
            c.pinned.insert(a, 1_500);
        });
        s.confirm(2_000);
        assert!(held(&s, 14_000), "the copy waits in a cold buffer");
        cold_tx.send_modify(|c| {
            c.pinned.insert(a, 1_501);
            c.pinned.insert(b, 1_000);
        });
        s.confirm(2_000);
        assert!(!held(&s, 16_000), "the row is written");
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
        assert!(matches!(
            map.lookup(&events[0].id, events[0].created_at),
            Seen::Known { .. }
        ));
        map.confirm(1);
        map.expire(47 * HOUR_MS);
        assert!(
            matches!(
                map.lookup(&events[0].id, events[0].created_at),
                Seen::Known { .. }
            ),
            "to the next pass"
        );
        map.expire(47 * HOUR_MS + 1_000);
        assert_eq!(
            map.lookup(&events[0].id, events[0].created_at),
            Seen::Unsure
        );

        assert_eq!(map.enter(&admitted(&events[1]), 2, Hold::Window), Seen::New);
        map.drop_epoch(2);
        assert_eq!(
            map.lookup(&events[1].id, events[1].created_at),
            Seen::Unsure
        );
    }
}
