//! The history runner against replay relays and the engines of compose.yaml, wired as the role wires it: the actors,
//! the admission stage with its hub, the chain of the writer as the SQL user `collect`, and `Runner`. The clock of the
//! plan is the test's: each step reads it once and moves it on by `STEP_S`, so a window closes 10 min after its last
//! session at the next step, and the test counts the steps. The record is read with the SQL of this file.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::verify;
use bigbrotr_core::{Event, EventId, KindPolicy, Level, Method, Received, RelayId, SessionId};
use bigbrotr_net::actor::{self, Ids, Limits, Report, Shared, Stop};
use bigbrotr_net::addr::{Clock as NetClock, Table, TokioClock};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_replay::{Class as ReplayClass, Config, Hostile, Nip77, Rate};
use bigbrotr_store::chain::{self, Item};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Ack;
use prometheus_client::registry::Registry;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::super::StoreIds;
use super::super::admit::{self, Admission, Hub};
use super::super::flow::{self, Actors};
use super::super::metrics;
use super::*;

/// The UTC months of the test, from the calendar: 2023-10-01, 2023-11-01, 2023-12-01 at 00:00.
const OCT_1: u64 = 1_696_118_400;
const NOV_1: u64 = 1_698_796_800;
const DEC_1: u64 = 1_701_388_800;
/// 2023-10-15 00:00: the events of the older month start here; `synthetic` starts at 2023-11-14.
const OCT_15: u64 = 1_697_328_000;
/// The clock of the plan at its first step: 2023-12-05 00:00.
const START_S: u64 = DEC_1 + 4 * 86_400;
/// Each step moves the plan's clock on by this: one past the 10 min of `plan::CLOSE_AFTER_S`.
const STEP_S: u64 = 601;
/// A wait on the engines or the relays that passes this is a failure, never a pass.
const DEADLINE: Duration = Duration::from_secs(120);

/// Every name is the loopback address of the replay relays.
struct Loopback;

impl Resolve for Loopback {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    }
}

/// The relays of a replay server by names that the URL rules accept, one host each, with their registry ids.
async fn relays(db: &TempDb, net: &bigbrotr_replay::Handle) -> Vec<(RelayId, RelayUrl)> {
    let mut out = Vec::new();
    for i in 0..net.urls().len() {
        let url = canonical(&format!("ws://r{i}.replay.test:{}", net.addr(i).port())).unwrap();
        out.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
    }
    out
}

/// What the tap between the actors and the stage saw, and the NEG ends it holds back.
#[derive(Default)]
struct Tapped {
    /// The need ids of each session.
    need: HashMap<SessionId, Vec<EventId>>,
    /// The ends of NEG sessions with a need list that the tap did not pass while `hold_neg_end` held.
    held: Vec<SessionId>,
}

/// collect's history as the role wires it, on the plan clock of the test.
struct Role {
    acks: watch::Receiver<Option<Ack>>,
    /// While true, no item reaches the chain: no epoch is acknowledged.
    hold_chain: watch::Sender<bool>,
    /// While true, the tap keeps the end of each NEG session with a need list from the stage.
    hold_neg_end: watch::Sender<bool>,
    tapped: Arc<Mutex<Tapped>>,
    /// The steps of the plan so far: each read of its clock.
    steps: Arc<AtomicU64>,
    actors: Actors,
    runner_stop: oneshot::Sender<()>,
    runner: JoinHandle<()>,
    stopping: oneshot::Sender<()>,
    tasks: Vec<JoinHandle<()>>,
    stage: JoinHandle<()>,
    chain: JoinHandle<Result<(), bigbrotr_store::Error>>,
}

impl Role {
    /// Starts the role on `relays`, after the start repair of `collect::repair`, with `since` and a credit that never
    /// stops history.
    async fn start(db: &TempDb, relays: &[(RelayId, RelayUrl)], since: u64) -> Role {
        let mut writer = db.writer().await;
        super::super::repair(db.store(), &mut writer).await.unwrap();
        let store = Arc::new(db.store_as("collect").await);
        let (items, mut items_rx) = mpsc::channel::<Item>(512);
        let (to_chain, chain_rx) = mpsc::channel::<Item>(512);
        let (hold_chain, mut held) = watch::channel(false);
        // The items wait here while the test holds the chain: the stage never waits on them.
        let forward = tokio::spawn(async move {
            let mut queue = std::collections::VecDeque::new();
            let mut open = true;
            loop {
                if !*held.borrow() {
                    while let Some(i) = queue.pop_front() {
                        if to_chain.send(i).await.is_err() {
                            return;
                        }
                    }
                }
                if !open && queue.is_empty() {
                    return;
                }
                tokio::select! {
                    i = items_rx.recv(), if open => match i {
                        Some(i) => queue.push_back(i),
                        None => open = false,
                    },
                    _ = held.changed() => {}
                }
            }
        });
        let (acks_tx, acks) = watch::channel(None);
        let chain = tokio::spawn(chain::run(chain_rx, writer, acks_tx));
        let mut registry = Registry::default();
        let map = admit::SharedMap::default();
        let (hub, toward) = Hub::new();
        let admission = Admission {
            read: admit::read_of(Arc::clone(&store)),
            want: admit::want_of(Arc::clone(&store)),
            metrics: metrics::register(&mut registry),
            queue_max: fallback::BATCH,
            map: Arc::clone(&map),
            loaded: None,
            shares: flow::Shares::default(),
            hub: Some(hub.clone()),
        };
        let unserved = admission.metrics.unserved_ids.clone();
        let (stage_tx, stage_rx) = mpsc::channel(512);
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(admit::stage(
            stage_rx,
            stage_tx.clone(),
            HashMap::new(),
            items,
            acks.clone(),
            admission,
            stopping_rx,
        ));
        let (sink, mut tap_rx) = mpsc::channel::<Report>(512);
        let tapped = Arc::new(Mutex::new(Tapped::default()));
        let (hold_neg_end, hold_end) = watch::channel(false);
        let tap = {
            let (tapped, stage_tx) = (Arc::clone(&tapped), stage_tx.clone());
            tokio::spawn(async move {
                while let Some(r) = tap_rx.recv().await {
                    match &r {
                        Report::Need { session, ids } => {
                            let mut t = tapped.lock().unwrap();
                            t.need
                                .entry(*session)
                                .or_default()
                                .extend(ids.iter().copied());
                        }
                        Report::SessionEnd(e)
                            if e.method == Method::Neg
                                && *hold_end.borrow()
                                && tapped.lock().unwrap().need.contains_key(&e.session) =>
                        {
                            tapped.lock().unwrap().held.push(e.session);
                            continue;
                        }
                        _ => {}
                    }
                    if stage_tx.send(r).await.is_err() {
                        return;
                    }
                }
            })
        };
        let writer_ids = db.writer().await;
        let ids: Arc<dyn Ids> = Arc::new(StoreIds {
            block: tokio::sync::Mutex::new(writer_ids.session_ids()),
        });
        let clock: Arc<dyn NetClock> = Arc::new(TokioClock::default());
        let shared = Shared {
            guard: Guard::default(),
            resolver: Arc::new(Loopback),
            table: Table::new(Arc::clone(&clock), &NetMetrics::default()),
            clock,
            ids: Arc::clone(&ids),
            limits: Limits::start(512 << 10),
            policy: Arc::new(KindPolicy::all(Level::Full)),
            fingerprints: admit::fingerprints(&map),
        };
        let pool = Pool::new(64 << 20, 64 << 20, 64 << 20);
        pool.credit().set(64 << 20);
        let actors: Actors = Arc::new(RwLock::new(
            relays
                .iter()
                .map(|(id, url)| {
                    let a = actor::spawn(
                        *id,
                        url.clone(),
                        None,
                        shared.clone(),
                        pool.clone(),
                        sink.clone(),
                    );
                    (*id, a)
                })
                .collect(),
        ));
        let steps = Arc::new(AtomicU64::new(0));
        let plan_clock: super::Clock = {
            let steps = Arc::clone(&steps);
            Arc::new(move || {
                let n = steps.fetch_add(1, Ordering::SeqCst);
                UNIX_EPOCH + Duration::from_secs(START_S + n * STEP_S)
            })
        };
        let runner = Runner::new(
            Parts {
                store: Arc::clone(&store),
                hub,
                toward,
                stage: stage_tx.clone(),
                actors: Arc::clone(&actors),
                urls: relays.iter().cloned().collect(),
                spawn: {
                    let (shared, pool, sink) = (shared.clone(), pool.clone(), sink.clone());
                    Box::new(move |id, url| {
                        actor::spawn(id, url, None, shared.clone(), pool.clone(), sink.clone())
                    })
                },
                ids,
                map,
                credit: pool.credit(),
                table: shared.table.clone(),
                unserved,
            },
            Setup {
                listed: relays.iter().map(|(_, u)| u.as_str().to_owned()).collect(),
                networks: vec![Network::Clearnet],
                since: Some(since),
                provenance: true,
                every: Duration::from_millis(200),
                clock: plan_clock,
            },
        );
        drop(sink);
        let (runner_stop, runner_stopped) = oneshot::channel();
        let runner = tokio::spawn(runner.run(runner_stopped));
        Role {
            acks,
            hold_chain,
            hold_neg_end,
            tapped,
            steps,
            actors,
            runner_stop,
            runner,
            stopping,
            tasks: vec![forward, tap],
            stage,
            chain,
        }
    }

    fn steps(&self) -> u64 {
        self.steps.load(Ordering::SeqCst)
    }

    /// Waits over acknowledged epochs and plan steps until `probe` holds.
    async fn until<F, Fut>(&mut self, what: &str, mut probe: F)
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let waited = tokio::time::timeout(DEADLINE, async {
            while !probe().await {
                let _ = tokio::time::timeout(Duration::from_millis(200), self.acks.changed()).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "not reached: {what}");
    }

    /// The clean stop of the role: the runner, then the actors, then the stage and the chain.
    async fn stop(self) {
        let Role {
            runner_stop,
            runner,
            actors,
            stopping,
            tasks,
            stage,
            chain,
            hold_chain,
            ..
        } = self;
        hold_chain.send_replace(false);
        let _ = stopping.send(());
        let _ = runner_stop.send(());
        runner.await.unwrap();
        let actors = std::mem::take(&mut *actors.write().unwrap());
        for a in actors.values() {
            a.stop(Stop::Clean);
        }
        for a in actors.into_values() {
            a.join().await;
        }
        for t in tasks {
            t.await.unwrap();
        }
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
    }

    /// A `kill -9`: every task ends where it is, with nothing more written.
    fn kill(self) {
        self.runner.abort();
        for t in &self.tasks {
            t.abort();
        }
        self.stage.abort();
        self.chain.abort();
        let actors = std::mem::take(&mut *self.actors.write().unwrap());
        drop(actors);
    }
}

/// The written windows of the closed history sessions of each relay, from `sessions FINAL`.
async fn written(db: &TempDb) -> BTreeMap<u32, Vec<(u64, u64)>> {
    let rows: Vec<(u32, u64, u64)> = db
        .clickhouse()
        .query(
            "SELECT relay, t_from, t_to FROM sessions FINAL WHERE method IN ('req', 'neg') AND status != 'open' \
             AND t_from < t_to AND toInt128(t_to) * 1000 <= toUnixTimestamp64Milli(started) ORDER BY relay, t_from",
        )
        .fetch_all()
        .await
        .unwrap();
    let mut out: BTreeMap<u32, Vec<(u64, u64)>> = BTreeMap::new();
    for (r, f, t) in rows {
        out.entry(r).or_default().push((f, t));
    }
    out
}

/// Every second of `[from, to)` is in one of `windows`.
fn holds(windows: &[(u64, u64)], from: u64, to: u64) -> bool {
    let mut at = from;
    while at < to {
        match windows
            .iter()
            .filter(|(f, t)| *f <= at && at < *t)
            .map(|(_, t)| *t)
            .max()
        {
            Some(end) => at = end,
            None => return false,
        }
    }
    true
}

/// The history cursor of each relay, and the `t_from` of the written windows of its closed sessions, read in that
/// order: a cursor committed before the read of the sessions has its session in that read.
async fn cursors_proved(db: &TempDb) -> Vec<(u32, i64, bool)> {
    let cursors: Vec<(i32, i64)> = db
        .postgres()
        .query(
            "SELECT relay, pos FROM cursor WHERE stream = 'history' AND pos IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let windows = written(db).await;
    cursors
        .into_iter()
        .map(|(relay, pos)| {
            let relay = u32::try_from(relay).unwrap();
            let proved = windows
                .get(&relay)
                .is_some_and(|ws| ws.iter().any(|(f, _)| i64::try_from(*f).unwrap() == pos));
            (relay, pos, proved)
        })
        .collect()
}

fn hex_ids(events: &[Event]) -> BTreeSet<String> {
    events.iter().map(|e| hex::encode(e.id.0)).collect()
}

async fn sighted(db: &TempDb, relay: RelayId) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ?")
        .bind(relay.0)
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

// scheduler::history_covers_replay. Property: the role's history covers every id of every relay, by its class, and
// proves each cursor before it moves. 3 paged and 2 NIP-77 replay relays hold the same 60 events in 2023-10 and
// 2023-11; `since` is 2023-10-01 and the plan's clock starts at 2023-12-05. Each relay is probed (its class from the
// replay, never from the test), then walked or reconciled month by month; the NIP-77 relays fetch their wanted
// bodies. The chain is held from the 2nd plan step to the 5th: no epoch is acknowledged while sessions end, so the
// plan reads their written windows from RAM, and no window is asked twice. Oracles, with SQL of this test: the
// written windows of `sessions FINAL` of each relay hold [2023-10-01, 2023-12-01) and every replay id, each relay has
// a sighting of each id, the written windows of a relay never overlap, each history cursor read at an ack is the
// `t_from` of a closed session of its relay; and the request log of each paged relay holds no walk twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_covers_replay() {
    let db = TempDb::new().await;
    let events: Vec<Event> = synthetic_at(30, OCT_15)
        .into_iter()
        .chain(synthetic(30))
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 5,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![
            ReplayClass::Paged,
            ReplayClass::Paged,
            ReplayClass::Paged,
            ReplayClass::Nip77(Nip77::default()),
            ReplayClass::Nip77(Nip77::default()),
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let mut role = Role::start(&db, &relays, OCT_1).await;
    let mut held_from = None;
    let ids = hex_ids(&events);
    let want: Vec<u32> = relays.iter().map(|(r, _)| r.0).collect();
    let done = |w: &BTreeMap<u32, Vec<(u64, u64)>>| {
        want.iter()
            .all(|r| w.get(r).is_some_and(|ws| holds(ws, OCT_1, DEC_1)))
    };
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "history did not cover every relay"
        );
        let steps = role.steps();
        if held_from.is_none() && steps >= 2 {
            role.hold_chain.send_replace(true);
            held_from = Some(steps);
        }
        if let Some(from) = held_from
            && steps >= from + 3
        {
            role.hold_chain.send_replace(false);
        }
        for (relay, pos, proved) in cursors_proved(&db).await {
            assert!(
                proved,
                "relay {relay}: cursor {pos} with no closed session that starts there"
            );
        }
        if done(&written(&db).await) && !*role.hold_chain.borrow() {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(200), role.acks.changed()).await;
    }
    // The last moves commit with the epoch of their final rows: each cursor reaches 2023-10-01, proved at each read.
    role.until("every history cursor at 2023-10-01", || async {
        let read = cursors_proved(&db).await;
        for (relay, pos, proved) in &read {
            assert!(
                proved,
                "relay {relay}: cursor {pos} with no closed session that starts there"
            );
        }
        read.len() == relays.len()
            && read
                .iter()
                .all(|(_, pos, _)| *pos == i64::try_from(OCT_1).unwrap())
    })
    .await;
    // Each paged relay served each id. A NIP-77 relay announces the ids whose bodies the walks stored: those `neg`
    // sightings wait for the samples of #586, so only the record of each body is checked there.
    role.until(
        "a sighting of each id on each paged relay, and each body",
        || async {
            let mut all = true;
            for (r, _) in &relays[..3] {
                all &= sighted(&db, *r).await.is_superset(&ids);
            }
            let stored: BTreeSet<String> = db
                .clickhouse()
                .query("SELECT lower(hex(id)) FROM events FINAL")
                .fetch_all::<String>()
                .await
                .unwrap()
                .into_iter()
                .collect();
            all && stored == ids
        },
    )
    .await;
    let steps = role.steps();
    role.stop().await;
    assert!(steps >= held_from.unwrap() + 3);

    let windows = written(&db).await;
    for (r, _) in &relays {
        let ws = &windows[&r.0];
        for e in &events {
            assert!(
                ws.iter()
                    .any(|(f, t)| *f <= e.created_at && e.created_at < *t),
                "relay {}: {}",
                r.0,
                e.created_at
            );
        }
        for pair in ws.windows(2) {
            assert!(
                pair[0].1 <= pair[1].0,
                "relay {}: windows overlap: {pair:?}",
                r.0
            );
        }
    }
    for i in 0..3 {
        let mut walks = HashSet::new();
        for f in net.counters(i).reqs.into_iter().flat_map(|q| q.filters) {
            if let (Some(since), Some(until)) = (f.since, f.until)
                && f.ids.is_none()
            {
                // A walk's first page asks its whole window; a page after it asks a lower `until`.
                assert!(
                    walks.insert((since, until)),
                    "relay {i}: the request {since}..{until} went out twice"
                );
            }
        }
        assert!(!walks.is_empty(), "relay {i} was never walked");
    }
    let classes: Vec<(i32, String)> = db
        .postgres()
        .query(
            "SELECT relay, class::text FROM relay_status ORDER BY relay",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        classes.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>(),
        ["paged", "paged", "paged", "nip77", "nip77"]
    );
}

async fn pg_count(db: &TempDb, sql: &str, relay: RelayId) -> i64 {
    let relay = i32::try_from(relay.0).unwrap();
    db.postgres()
        .query_one(sql, &[&relay])
        .await
        .unwrap()
        .get(0)
}

/// The NEG sessions of `relay` as (status, t_from, t_to, filter), oldest first.
async fn neg_rows(db: &TempDb, relay: RelayId) -> Vec<(String, u64, u64)> {
    db.clickhouse()
        .query("SELECT toString(status), t_from, t_to FROM sessions FINAL WHERE relay = ? AND method = 'neg' ORDER BY id")
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

// neg::wanted_survives_crash. Property: the announcement of a body that no relay gave yet survives a crash, and is
// fetched after it. A NIP-77 replay relay holds 20 events of 2023-11 whose bodies the record does not hold; its NEG
// session of 2023-11 writes 20 `wanted` rows, and the role is killed before the fetch (the tap holds the end of the
// session from the stage): the rows stay and no body is stored. After the restart and its start repair, the plan asks
// 2023-11 again and the fetch gets each body: each id has its sighting on the relay, every `wanted` row is deleted, no
// row stays `open` (an open row on disk at the kill is `interrupted`), and a new `neg` row covers 2023-11 `ok`.
// Source of truth: the 20 ids of the corpus given to the replay relay; the rows read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wanted_survives_crash() {
    let db = TempDb::new().await;
    let events = synthetic(20);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until("20 wanted rows, the end of their session held", || async {
        let rows = pg_count(&db, "SELECT count(*) FROM wanted WHERE relay = $1", relay).await;
        rows == 20 && !tapped.lock().unwrap().held.is_empty()
    })
    .await;
    role.kill();
    assert_eq!(
        pg_count(&db, "SELECT count(*) FROM wanted WHERE relay = $1", relay).await,
        20
    );
    let stored: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(stored, 0);
    // The open row of the session is on disk when its epoch was acknowledged before the kill.
    let had_open = neg_rows(&db, relay).await.iter().any(|(s, ..)| s == "open");

    let mut role = Role::start(&db, &relays, NOV_1).await;
    let ids = hex_ids(&events);
    role.until(
        "each body fetched, every wanted row deleted, 2023-11 covered",
        || async {
            let rows = pg_count(&db, "SELECT count(*) FROM wanted WHERE relay = $1", relay).await;
            let covered = neg_rows(&db, relay)
                .await
                .iter()
                .any(|(s, f, t)| s == "ok" && *f == NOV_1 && *t == DEC_1);
            rows == 0 && covered && sighted(&db, relay).await.is_superset(&ids)
        },
    )
    .await;
    role.stop().await;
    let rows = neg_rows(&db, relay).await;
    assert!(!rows.iter().any(|(s, ..)| s == "open"), "{rows:?}");
    assert!(
        !had_open || rows.iter().any(|(s, f, t)| s == "interrupted" && f == t),
        "{rows:?}"
    );
    let req: u64 = db
        .clickhouse()
        .query("SELECT uniqExact(id) FROM sightings WHERE relay = ? AND method = 'req'")
        .bind(relay.0)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(req, 20);
}

// scheduler::registry_change_interrupts. Property: a relay set to `blocked` loses its actor at the next read of the
// registry, and its open sessions end `interrupted` at the instant of that read. A paged replay relay that writes 2,000
// bytes a second (`Hostile::Slow`) walks 300 events of 2023-11, so its history session is open when the test blocks
// the relay by SQL at `t0`. Oracles: the final rows read with SQL (the history and the live session end `interrupted`,
// each between `t0` and one read period plus its slack after it); the actors of the role; no history session starts
// after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registry_change_interrupts() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(300),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::Slow { bytes_per_s: 2_000 }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let open_req = || async {
        db.clickhouse()
            .query(
                "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'req' AND status = 'open' \
                 AND JSONExtractUInt(filter, 'since') = ?",
            )
            .bind(relay.0)
            .bind(NOV_1)
            .fetch_one::<u64>()
            .await
            .unwrap()
    };
    role.until("the walk of 2023-11 runs", || async {
        open_req().await == 1
    })
    .await;
    let t0 = admit::now_ms();
    db.postgres()
        .execute(
            "UPDATE relay SET state = 'blocked' WHERE id = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap();
    role.until("the walk and the live session closed", || async {
        let n: u64 = db
            .clickhouse()
            .query("SELECT count() FROM sessions FINAL WHERE relay = ? AND status = 'open'")
            .bind(relay.0)
            .fetch_one()
            .await
            .unwrap();
        n == 0
    })
    .await;
    assert!(!role.actors.read().unwrap().contains_key(&relay));
    let sessions_before: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions FINAL WHERE relay = ?")
        .bind(relay.0)
        .fetch_one()
        .await
        .unwrap();
    let steps = role.steps();
    let counter = Arc::clone(&role.steps);
    role.until("3 more reads", || async {
        counter.load(Ordering::SeqCst) >= steps + 3
    })
    .await;
    role.stop().await;
    let rows: Vec<(String, String, i64)> = db
        .clickhouse()
        .query(
            "SELECT toString(method), toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE relay = ? ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        u64::try_from(rows.len()).unwrap(),
        sessions_before,
        "a session after the block: {rows:?}"
    );
    for m in ["req", "live"] {
        let (_, status, ended) = rows.iter().rev().find(|(method, ..)| method == m).unwrap();
        assert_eq!(status, "interrupted", "{m}: {rows:?}");
        assert!(
            (t0..t0 + 5_000).contains(ended),
            "{m} ended at {ended}, blocked at {t0}"
        );
    }
}

/// The probe fields of `relay`: class, `probed_at` in Unix seconds, page.
async fn probe_row(
    db: &TempDb,
    relay: RelayId,
) -> Option<(Option<String>, Option<i64>, Option<i32>)> {
    db.postgres()
        .query_opt(
            "SELECT class, extract(epoch FROM probed_at)::bigint, page FROM relay_status WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
}

// scheduler::probe_writes_class. Property: a relay with no class is probed at start, and again after 3 NIP-77 errors
// in a row. A replay relay with NIP-77 off (`Class::Paged`: `NEG-ERR` to every `NEG-OPEN`, `CLOSED` to `COUNT`)
// gets class `paged`, a `probed_at` and page 500 in its row. The test then writes class `nip77` into the row with a
// `probed_at` of the plan's clock, as a relay that turned NIP-77 off since its probe: its next NEG sessions end
// `interrupted` by the relay, and after the third in a row the relay is probed again: class `paged` and a later
// `probed_at`. Oracles: the row and `sessions FINAL`, read with SQL of this test; the class of the replay relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn probe_writes_class() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(10),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    assert_eq!(probe_row(&db, relay).await, None);
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("the probe of a relay with no class", || async {
        matches!(
            probe_row(&db, relay).await,
            Some((Some(_), Some(_), Some(_)))
        )
    })
    .await;
    let (class, first, page) = probe_row(&db, relay).await.unwrap();
    assert_eq!((class.as_deref(), page), (Some("paged"), Some(500)));

    let at = i64::try_from(START_S + role.steps() * STEP_S).unwrap();
    db.postgres()
        .execute(
            "UPDATE relay_status SET class = 'nip77', probed_at = to_timestamp($2::bigint) WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap(), &at],
        )
        .await
        .unwrap();
    role.until("class paged again, from a later probe", || async {
        let (class, probed, _) = probe_row(&db, relay).await.unwrap();
        class.as_deref() == Some("paged") && probed > Some(at)
    })
    .await;
    role.stop().await;
    let rows = neg_rows(&db, relay).await;
    let failed = rows.iter().filter(|(s, ..)| s == "interrupted").count();
    assert!(failed >= 3, "{rows:?}");
    assert!(
        rows.iter().all(|(s, f, t)| s == "interrupted" && f == t),
        "{rows:?}"
    );
    assert!(first.is_some());
}

// neg::local_set_own_sightings_only. Property: the local set of a NIP-77 session holds the ids that its relay gave to
// this installation and no other: not a sighting of another relay. A NIP-77 replay relay A holds 3 events of
// 2023-11; the record holds a sighting of the first on A and of the second on another relay B, both `src` 0, written
// by the writer. A's NEG session of 2023-11 needs the second and the third, never the first. An imported sighting
// (`src` above 0) has no writer before the import of v0.4; `dedupe::Window::read` leaves it out by its `src`.
// Oracle: the need lists that the actor reported, taken by the tap before the stage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_set_own_sightings_only() {
    let db = TempDb::new().await;
    let events = synthetic(3);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let a = relays[0].0;
    let b = db
        .store()
        .relay_id(&canonical("wss://b.example").unwrap(), "operator")
        .await
        .unwrap();
    let mut writer = db.writer().await;
    let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
    let mut epoch = testkit::epoch(1);
    for (e, relay) in [(&events[0], a), (&events[1], b)] {
        let r = Received {
            relay,
            session: SessionId(1),
            method: Method::Req,
            raw: e.to_json().into(),
            recv_ms: admit::now_ms(),
            permit: pool.try_take(PoolKind::Live, 1).unwrap(),
        };
        let copy = verify::admit(&r, &KindPolicy::all(Level::Full), 512 << 10, |_| None).unwrap();
        epoch.push(copy, Seen::New);
    }
    let now = admit::now_ms();
    testkit::seal(&mut epoch, now, now);
    writer.commit(&epoch).await.unwrap();
    drop(writer);
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("a need list of 2 ids", || async {
        tapped
            .lock()
            .unwrap()
            .need
            .values()
            .map(Vec::len)
            .sum::<usize>()
            >= 2
    })
    .await;
    role.until("2023-11 covered", || async {
        neg_rows(&db, a)
            .await
            .iter()
            .any(|(s, f, t)| s == "ok" && *f == NOV_1 && *t == DEC_1)
    })
    .await;
    role.stop().await;
    let need: BTreeSet<EventId> = tapped
        .lock()
        .unwrap()
        .need
        .values()
        .flatten()
        .copied()
        .collect();
    assert_eq!(need, BTreeSet::from([events[1].id, events[2].id]));
}
