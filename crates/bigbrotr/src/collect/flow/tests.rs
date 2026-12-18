//! The flow control of collect against real actors, replay relays and the engines of compose.yaml. Each wait is on an
//! event (a report of an actor, an acknowledged epoch, the end of a governor tick), never on a sleep.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, KindPolicy, Level, Method, RelayId, SessionId};
use bigbrotr_net::actor::{self, Ids, Limits, Report, Shared, Stop};
use bigbrotr_net::addr::{Clock as NetClock, Table, TokioClock};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_replay::{Config, Hostile, Rate};
use bigbrotr_store::chain;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::fallback;
use bigbrotr_store::governor::{self, Governor, Live};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::pg::rows;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::transfer::Received;
use bigbrotr_store::writer::{Ack, ColdBytes};
use prometheus_client::registry::Registry;
use tokio::sync::{Mutex, mpsc, oneshot, watch};

use super::super::StoreIds;
use super::super::admit::{self, Admission};
use super::super::metrics;
use super::*;

/// A wait on the engines or the relays that passes this is a failure, never a pass.
const DEADLINE: Duration = Duration::from_secs(60);

struct Loopback;

impl Resolve for Loopback {
    async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    }
}

fn now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// What an actor told collect about a session: its relay, method, open or final status, and its filter.
#[derive(Debug)]
struct Saw {
    relay: RelayId,
    method: Method,
    status: Status,
    filter: String,
}

async fn next(saw: &mut mpsc::UnboundedReceiver<Saw>) -> Saw {
    tokio::time::timeout(DEADLINE, saw.recv())
        .await
        .expect("no session report in time")
        .expect("the tap ended")
}

/// Takes session reports until `want` holds for one, and returns it; `never` fails the test for any it passes.
async fn until(
    saw: &mut mpsc::UnboundedReceiver<Saw>,
    what: &str,
    want: impl Fn(&Saw) -> bool,
    never: impl Fn(&Saw) -> bool,
) -> Saw {
    loop {
        let s = next(saw).await;
        assert!(!never(&s), "{what}: an unexpected report {s:?}");
        if want(&s) {
            return s;
        }
    }
}

fn shared(ids: Arc<dyn Ids>, net: &NetMetrics, map: &admit::SharedMap) -> Shared<Loopback> {
    let clock: Arc<dyn NetClock> = Arc::new(TokioClock::default());
    Shared {
        guard: Guard::default(),
        resolver: Arc::new(Loopback),
        table: Table::new(Arc::clone(&clock), net),
        clock,
        ids,
        limits: Limits::start(512 << 10),
        policy: Arc::new(KindPolicy::all(Level::Full)),
        fingerprints: admit::fingerprints(map),
        bandwidth: None,
    }
}

/// The relay of each replay relay, one host each.
async fn relays(
    db: &TempDb,
    net: &bigbrotr_replay::Handle,
    n: usize,
) -> Vec<(RelayId, bigbrotr_core::url::RelayUrl)> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("ws://r{i}.replay.test:{}", net.addr(i).port())).unwrap();
        out.push((db.store().relay_id(&url, "operator").await.unwrap(), url));
    }
    out
}

// Property: past the history guard only the relays above the sole-source value get `CLOSE`; at the collection guard
// all do; no live socket is held unread meanwhile; on resume each relay subscribes again and asks its gap as `req`
// from the end of its live coverage − 120 s; every session of the run ends in the record. Source of truth:
// docs/spec/flow.md#governor (`sole_closed`, `closed`, `SoleSourceHigh` 25%), docs/spec/collect.md#live (rule 4, the
// 120 s margin of the recovery), docs/spec/flow.md#sole-source; the shares by hand: once both other relays read
// live, the test publishes the same 100 bodies on each, so each body that one makes new the other also gives, and
// neither is alone on any (by the first copy, each would hold about 50 of them); the flooding relay pushes bodies of
// its own at 20/s, so it alone passes 25%. The sample takes every id from 30 ids on, so a test of seconds reaches
// the floor. Hostile: a relay that floods new bodies. Race: the states change while copies flow. The admission stage
// reads as the SQL user `collect`.
#[tokio::test]
async fn guard_closes_subscriptions() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(3),
        relays: 2,
        rate: Rate::live(0.0),
        hostile: vec![Hostile::Flood {
            months: 0,
            per_s: 20,
        }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 3).await;
    let flood = relays[2].0;

    let writer = db.writer().await;
    let ids: Arc<dyn Ids> = Arc::new(StoreIds {
        block: Mutex::new(writer.session_ids()),
    });
    let (items, items_rx) = mpsc::channel(512);
    let (acks_tx, mut acks) = watch::channel(None);
    let chain = tokio::spawn(chain::run(items_rx, writer, acks_tx));
    let store = Arc::new(db.store_as("collect").await);
    let map = admit::SharedMap::default();
    let shares = Shares::new(Sample {
        every: 1,
        floor: 30,
    });
    let mut registry = Registry::default();
    let admission = Admission {
        read: admit::read_of(Arc::clone(&store)),
        want: admit::want_of(Arc::clone(&store)),
        announcers: admit::announcers_of(Arc::clone(&store)),
        metrics: metrics::register(&mut registry),
        queue_max: fallback::BATCH,
        map: Arc::clone(&map),
        loaded: None,
        shares: shares.clone(),
        hub: None,
    };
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
    // The tap: every report goes on to the stage; the session reports are told to the test too.
    let (tap, mut tapped) = mpsc::channel::<Report>(512);
    let (saw_tx, mut saw) = mpsc::unbounded_channel();
    let forward = tokio::spawn(async move {
        while let Some(r) = tapped.recv().await {
            let s = match &r {
                Report::SessionOpen(o) => Some(Saw {
                    relay: o.relay,
                    method: o.method,
                    status: Status::Open,
                    filter: o.filter.clone(),
                }),
                Report::SessionEnd(e) => Some(Saw {
                    relay: e.relay,
                    method: e.method,
                    status: e.status,
                    filter: e.filter.clone(),
                }),
                _ => None,
            };
            if let Some(s) = s {
                let _ = saw_tx.send(s);
            }
            if stage_tx.send(r).await.is_err() {
                return;
            }
        }
    });
    let net_metrics = NetMetrics::default();
    let pool = Pool::new(64 << 20, 64 << 20, 64 << 20);
    let shared = shared(ids, &net_metrics, &map);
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
                    tap.clone(),
                );
                (*id, a)
            })
            .collect(),
    ));
    drop(tap);
    let mut steer = Steer::new(
        pool.credit(),
        Pool::new(0, 1, 0).credit(),
        Arc::clone(&actors),
        shares.clone(),
    );

    let mut live_open = HashSet::new();
    while live_open.len() < 3 {
        let s = next(&mut saw).await;
        if s.method == Method::Live && s.status == Status::Open {
            live_open.insert(s.relay);
        }
    }
    // Each of the 100 bodies goes to both other relays, after both read live.
    let base = u64::try_from(now_ms() / 1_000).unwrap();
    for e in synthetic_at(100, base) {
        net.publish(0, e.clone());
        net.publish(1, e);
    }
    let only_flood: HashSet<RelayId> = [flood].into();
    // Both other relays have given all 100 bodies, each of them is alone on none, and only the flooding relay is above.
    let others: HashSet<RelayId> = relays.iter().map(|r| r.0).filter(|r| *r != flood).collect();
    tokio::time::timeout(DEADLINE, async {
        loop {
            let all = {
                let s = shares.0.lock().unwrap();
                s.ids.values().filter(|f| others.contains(&f.relay)).count()
            };
            let alone = alone(&shares);
            if all == 100
                && others.iter().all(|r| !alone.contains_key(r))
                && shares.above(SOLE_SOURCE_HIGH, now_ms()) == only_flood
            {
                break;
            }
            acks.changed().await.unwrap();
        }
    })
    .await
    .expect("the flooding relay never alone gave more than 25% of the new bodies");

    // `sole_closed`: the flooding relay closes; no live session of another relay ends.
    let sole_close_s = now_ms() / 1_000;
    steer.live(Live::SoleClosed, now_ms());
    let live_end = |s: &Saw| s.method == Method::Live && s.status != Status::Open;
    let ended = until(
        &mut saw,
        "sole_closed",
        |s| live_end(s) && s.relay == flood,
        |s| live_end(s) && s.relay != flood,
    )
    .await;
    assert_eq!(ended.status, Status::Interrupted);

    // `closed`: the two others close too; the flooding relay is not closed twice.
    let before_close_s = now_ms() / 1_000;
    steer.live(Live::Closed, now_ms());
    let mut closed = HashSet::new();
    while closed.len() < 2 {
        let s = until(&mut saw, "closed", live_end, |s| {
            live_end(s) && s.relay == flood
        })
        .await;
        assert_eq!(s.status, Status::Interrupted, "{s:?}");
        closed.insert(s.relay);
    }
    let after_close_s = now_ms() / 1_000 + 1;

    // `reading`: each relay asks its gap as `req` and opens a new live session.
    steer.live(Live::Reading, now_ms());
    let (mut gaps, mut reopened) = (HashMap::new(), HashSet::new());
    while gaps.len() < 3 || reopened.len() < 3 {
        let s = next(&mut saw).await;
        match (s.method, s.status) {
            (Method::Req, Status::Open) => {
                let f: serde_json::Value = serde_json::from_str(&s.filter).unwrap();
                gaps.insert(s.relay, f["since"].as_i64().unwrap());
            }
            (Method::Live, Status::Open) => {
                reopened.insert(s.relay);
            }
            _ => {}
        }
    }
    for (relay, _) in relays.iter().filter(|(r, _)| *r != flood) {
        let since = gaps[relay];
        assert!(
            (before_close_s - 120..=after_close_s - 120).contains(&since),
            "relay {relay:?}: the gap is asked from {since}, its live coverage ended in [{before_close_s}, {after_close_s}]"
        );
    }
    let since = gaps[&flood];
    assert!(
        (sole_close_s - 120..=before_close_s + 1 - 120).contains(&since),
        "the flooding relay asks from {since}: its live coverage ended in [{sole_close_s}, {before_close_s}]"
    );
    assert_eq!(
        net_metrics.read_pause_seconds.get(),
        0.0,
        "a live socket was held unread"
    );

    // The clean stop: every session ends, and the record holds each live session that a guard ended.
    let _ = stopping.send(());
    drop(steer);
    let actors = Arc::into_inner(actors).unwrap().into_inner().unwrap();
    for a in actors.values() {
        a.stop(Stop::Clean);
    }
    for a in actors.into_values() {
        a.join().await;
    }
    forward.await.unwrap();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();
    let rows: Vec<(u32, String, u64)> = db
        .clickhouse()
        .query(
            "SELECT relay, toString(status), count() FROM sessions FINAL WHERE method = 'live' \
             GROUP BY relay, status ORDER BY relay, status",
        )
        .fetch_all()
        .await
        .unwrap();
    for (relay, _) in &relays {
        let of = |status: &str| {
            rows.iter()
                .find(|(r, s, _)| *r == relay.0 && s == status)
                .map_or(0, |r| r.2)
        };
        assert_eq!(of("interrupted"), 1, "relay {relay:?}: {rows:?}");
        assert_eq!(of("open"), 0, "relay {relay:?}: {rows:?}");
        assert_eq!(of("ok"), 1, "relay {relay:?}: {rows:?}");
    }
}

// Property: while the cold total holds, the history pool gives no new permit and the governor's credit keeps its
// value; a permit taken before the hold stays; below 3/4 of the quota the credit returns; a relay at 32 MB of cold
// bytes stops its live reads and reads again below. Source of truth: docs/spec/flow.md#cold-quota (items 1 to 3, the
// hold ends below 3/4) and docs/spec/flow.md#path (step 6, 32 MB per relay). Race: a governor tick that raises the
// credit during the hold does not open the pool.
#[test]
fn cold_hold_keeps_the_governor_credit() {
    let pool = Pool::new(1, 1_000, 1);
    let wanted = Pool::new(0, 1_000, 0).credit();
    let steer = Steer::new(
        pool.credit(),
        wanted.clone(),
        Arc::default(),
        Shares::default(),
    );
    let mut cold = ColdBytes::default();
    wanted.set(800);
    steer.credit(&cold);
    let before = pool.try_take(PoolKind::History, 300).unwrap();

    cold.hold = true;
    steer.credit(&cold);
    assert_eq!(pool.credit().get(), 0);
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert_eq!(
        pool.in_use(PoolKind::History),
        300,
        "a permit is never revoked"
    );
    // A tick during the hold: the governor raises its credit, the pool stays at 0.
    wanted.set(1_000);
    steer.credit(&cold);
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert_eq!(wanted.get(), 1_000);

    cold.hold = false;
    steer.credit(&cold);
    assert_eq!(
        pool.credit().get(),
        1_000,
        "the credit after the hold is the governor's, not a climb from 0"
    );
    drop(before);
    assert!(pool.try_take(PoolKind::History, 1_000).is_some());
}

/// The id of number `n`: distinct for each `n`.
fn id(n: u64) -> EventId {
    let mut b = [0; 32];
    b[..8].copy_from_slice(&n.to_le_bytes());
    EventId(b)
}

/// The sampled ids of `shares` whose first relay is still alone on them, by relay.
fn alone(shares: &Shares) -> HashMap<RelayId, usize> {
    let s = shares.0.lock().unwrap();
    let mut out = HashMap::new();
    for f in s.ids.values().filter(|f| f.alone) {
        *out.entry(f.relay).or_default() += 1;
    }
    out
}

// Property: the share counts only the bodies of a relay that no other relay gave: a relay whose live bodies a second
// relay also sends, by any method and verdict, is not above the value, while a relay that floods bodies of its own
// is; a second copy from the same relay changes nothing; history bodies are in no share. Source of truth:
// docs/spec/flow.md#sole-source with the sample of the spec (1 in 64, floor 1,000); the counts by hand: relay 1 makes
// 60,000 bodies new and relay 2 sends each of them, relay 3 makes 40,000 new alone, so relay 3 holds 40% and relay 1
// 0% (by the first copy, relay 1 would hold 60%). Hostile: the flooding relay; it also sends each body twice.
#[test]
fn sole_source_counts_only_this_relay() {
    let shares = Shares::default();
    let now = 1_000 * 3_600_000;
    let methods = [Method::Live, Method::Req, Method::Neg];
    for n in 0..60_000 {
        shares.copy(RelayId(1), &id(n), Method::Live, true, now);
        let by = methods[usize::try_from(n % 3).unwrap()];
        shares.copy(RelayId(2), &id(n), by, false, now);
    }
    for n in 60_000..100_000 {
        shares.copy(RelayId(3), &id(n), Method::Live, true, now);
        shares.copy(RelayId(3), &id(n), Method::Live, false, now);
    }
    // History bodies: new, but by `req`, so in no share and not in the sample's total.
    for n in 100_000..200_000 {
        shares.copy(RelayId(4), &id(n), Method::Req, true, now);
    }
    let sampled = shares.0.lock().unwrap().ids.len();
    // 100,000 / 64 = 1,562; 6 standard deviations either way.
    assert!((1_330..=1_800).contains(&sampled), "{sampled} ids sampled");
    assert_eq!(
        shares.above(SOLE_SOURCE_HIGH, now),
        [RelayId(3)].into(),
        "only the relay alone on its bodies is above 25%"
    );
    assert!(!alone(&shares).contains_key(&RelayId(1)));
}

// Property: below the floor of sampled ids no relay has a share, even one alone on every body; at the floor it has.
// The key of each process draws its own sample. Source of truth: docs/spec/flow.md#sole-source (fewer than 1,000
// sampled ids: no share; a hash under a key of the process); the counts by hand.
#[test]
fn sole_source_floor_and_key() {
    let now = 1_000 * 3_600_000;
    let shares = Shares::default();
    // 30,000 / 64 = 469 sampled ids, far under 1,000.
    for n in 0..30_000 {
        shares.copy(RelayId(1), &id(n), Method::Live, true, now);
    }
    assert!(shares.above(SOLE_SOURCE_HIGH, now).is_empty());
    let few = Shares::new(Sample {
        every: 1,
        floor: 10,
    });
    for n in 0..9 {
        few.copy(RelayId(1), &id(n), Method::Live, true, now);
    }
    assert!(few.above(SOLE_SOURCE_HIGH, now).is_empty(), "9 ids of 10");
    few.copy(RelayId(1), &id(9), Method::Live, true, now);
    assert_eq!(few.above(SOLE_SOURCE_HIGH, now), [RelayId(1)].into());
    // Two processes sample other ids: a relay cannot learn the sample of one from another.
    let other = Shares::default();
    for n in 0..30_000 {
        other.copy(RelayId(1), &id(n), Method::Live, true, now);
    }
    let (a, b) = (shares.0.lock().unwrap(), other.0.lock().unwrap());
    let both = a.ids.keys().filter(|k| b.ids.contains_key(k)).count();
    // Independent samples share about 469 / 64 = 7 ids.
    assert!(both < 60, "{both} ids in both samples");
}

// Property: the share covers the last 24 h: an hour older than 24 h leaves the sum and its ids leave the sample, so a
// copy that comes later changes no share; a relay at exactly the value is not above it. Source of truth:
// docs/spec/flow.md#sole-source (the last 24 h, hourly buckets), docs/spec/flow.md#alerts (more than 25%); the counts
// by hand.
#[test]
fn sole_source_of_the_last_24_hours() {
    let shares = Shares::new(Sample { every: 1, floor: 1 });
    let hour = 3_600_000;
    let start = 1_000 * hour;
    for n in 0..6 {
        shares.copy(RelayId(1), &id(n), Method::Live, true, start);
    }
    for n in 6..8 {
        shares.copy(RelayId(2), &id(n), Method::Live, true, start + hour);
        shares.copy(RelayId(3), &id(n + 2), Method::Live, true, start + hour);
    }
    // 6, 2, 2 of 10: only relay 1 is above 25%.
    assert_eq!(
        shares.above(SOLE_SOURCE_HIGH, start + hour),
        [RelayId(1)].into()
    );
    // 24 h after the first hour it leaves: 2 and 2 of 4 are 50% each.
    assert_eq!(
        shares.above(SOLE_SOURCE_HIGH, start + 24 * hour),
        [RelayId(2), RelayId(3)].into()
    );
    // A live body of the next hour drops the ids of the first one from the sample.
    shares.copy(RelayId(5), &id(11), Method::Live, true, start + 24 * hour);
    assert_eq!(shares.0.lock().unwrap().ids.len(), 5);
    // One of 4 is exactly 25%: not above.
    let even = Shares::new(Sample { every: 1, floor: 1 });
    for r in 1..=4 {
        even.copy(RelayId(r), &id(u64::from(r)), Method::Live, true, start);
    }
    assert!(even.above(SOLE_SOURCE_HIGH, start).is_empty());
    assert!(Shares::default().above(SOLE_SOURCE_HIGH, start).is_empty());
}

/// Session ids from a counter: no PostgreSQL connection but the governor's.
struct Counter(AtomicU64);

impl Ids for Counter {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        Box::pin(async move { SessionId(self.0.fetch_add(1, Ordering::Relaxed) + 1) })
    }
}

/// The ticks of the test: `tick` tells the test that the tick before has ended, then waits for the next time. The
/// loop calls it again after each other event too, and a call that a select dropped received nothing: only a time
/// that was received is told as ended.
struct Steps {
    times: mpsc::Receiver<SystemTime>,
    done: mpsc::UnboundedSender<()>,
    received: bool,
}

impl governor::Clock for Steps {
    async fn tick(&mut self) -> Option<SystemTime> {
        if std::mem::replace(&mut self.received, false) {
            let _ = self.done.send(());
        }
        let at = self.times.recv().await;
        self.received = true;
        at
    }
}

// Property: the governor of collect closes every live subscription at the collection guard, reading the engines as
// the SQL user `collect`; after PostgreSQL ends its connection, the tick that cannot write the row opens a new store,
// and the next tick writes the row again, while PostgreSQL that takes no connection only delays it. Source of truth:
// docs/spec/flow.md#governor (the collection guard closes every live subscription; the row every tick), the finding
// on #1388 (the PostgreSQL connection of `Store` is never opened again); the guard of a free space below
// `disk_free_min` = 1 EiB by hand. Hostile: PostgreSQL restarts under the governor; restricted: the user `collect`.
#[tokio::test]
async fn governor_closes_live_and_survives_a_postgres_restart() {
    let db = Arc::new(TempDb::new().await);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(3),
        relays: 1,
        rate: Rate::live(5.0),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 1).await;
    let (sink, mut reports) = mpsc::channel(512);
    let net_metrics = NetMetrics::default();
    let pool = Pool::new(64 << 20, 1 << 20, 64 << 20);
    let map = admit::SharedMap::default();
    let ids: Arc<dyn Ids> = Arc::new(Counter(AtomicU64::new(0)));
    let shared = shared(ids, &net_metrics, &map);
    let (relay, url) = relays[0].clone();
    let actors: Actors = Arc::new(RwLock::new(
        [(
            relay,
            actor::spawn(relay, url, None, shared, pool.clone(), sink),
        )]
        .into(),
    ));
    let next_live = async |reports: &mut mpsc::Receiver<Report>| loop {
        let r = tokio::time::timeout(DEADLINE, reports.recv())
            .await
            .expect("no report in time")
            .expect("the actor ended");
        match r {
            Report::SessionOpen(o) if o.method == Method::Live => return Status::Open,
            Report::SessionEnd(e) if e.method == Method::Live => return e.status,
            _ => {}
        }
    };
    assert_eq!(next_live(&mut reports).await, Status::Open);

    let wanted = Pool::new(0, 1 << 20, 0).credit();
    let (chain_times, chain_times_rx) = chain_times();
    let limits = governor::Limits {
        max: 1 << 20,
        disk_free_min: disk::DiskFreeMin::Bytes(1 << 60),
        transfer_per_month: 0,
    };
    let reconnect = Arc::clone(&db);
    let flow = Flow {
        governor: Governor::new(
            wanted.clone(),
            limits,
            Received::default(),
            chain_times_rx,
            watch::channel(None).1,
            watch::channel(governor::EPOCH_MIN).0,
            watch::channel(serde_json::Value::Null).1,
            StoreMetrics::default(),
        ),
        steer: Steer::new(
            pool.credit(),
            wanted,
            Arc::clone(&actors),
            Shares::default(),
        ),
        cold: watch::channel(ColdBytes::default()).1,
        acks: watch::channel::<Option<Ack>>(None).1,
        chain_times,
        connect: Box::new(move || {
            let db = Arc::clone(&reconnect);
            // `store_as` fails the test on an error: a PostgreSQL that takes no connection answers here first.
            Box::pin(async move {
                Coordination::connect(&db.postgres_url()).await?;
                Ok(db.store_as("collect").await)
            })
        }),
    };
    let (times, times_rx) = mpsc::channel(1);
    let (done, mut ended) = mpsc::unbounded_channel();
    let task = tokio::spawn(flow.run(
        db.store_as("collect").await,
        Steps {
            times: times_rx,
            done,
            received: false,
        },
    ));
    let tick = async |times: &mpsc::Sender<SystemTime>,
                      ended: &mut mpsc::UnboundedReceiver<()>,
                      s: u64| {
        let at = UNIX_EPOCH + Duration::from_secs(s);
        times.send(at).await.unwrap();
        tokio::time::timeout(DEADLINE, ended.recv())
            .await
            .unwrap()
            .unwrap();
        at
    };
    // The test's own connection: the terminate below spares it.
    let row_at = async || {
        rows::governor::read(db.postgres())
            .await
            .unwrap()
            .map(|g| (g.at, g.live))
    };
    let base = u64::try_from(now_ms() / 1_000).unwrap();

    let t1 = tick(&times, &mut ended, base).await;
    assert_eq!(row_at().await, Some((t1, Live::Closed)));
    assert_eq!(next_live(&mut reports).await, Status::Interrupted);

    // PostgreSQL ends every connection of the database but the test's, and takes no new one for two ticks.
    db.allow_connections(false).await;
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap();
    tick(&times, &mut ended, base + 10).await;
    tick(&times, &mut ended, base + 20).await;
    db.allow_connections(true).await;
    assert_eq!(
        row_at().await,
        Some((t1, Live::Closed)),
        "no row while PostgreSQL takes no connection"
    );
    // This tick still has the broken store: it opens the new one.
    tick(&times, &mut ended, base + 30).await;
    let t5 = tick(&times, &mut ended, base + 40).await;
    assert_eq!(row_at().await, Some((t5, Live::Closed)));

    drop(times);
    task.await.unwrap();
    let actors = Arc::into_inner(actors).unwrap().into_inner().unwrap();
    for a in actors.into_values() {
        a.stop(Stop::Clean);
        a.join().await;
    }
}
