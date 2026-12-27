//! The flow control of collect against real actors, replay relays and the engines of compose.yaml. Each wait is on an
//! event (a report of an actor, an acknowledged epoch, the end of a governor tick), never on a sleep.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::{Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{EventId, KindPolicy, Level, Method, RelayId, SessionId};
use bigbrotr_net::actor::{self, Ids, Limits, Report, Shared, Stop, status as net_status};
use bigbrotr_net::addr::{Clock, Table, TokioClock};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, sized_at, synthetic, synthetic_at};
use bigbrotr_replay::{Config, Hostile, RATE_NOTICE, Rate, Refusal};
use bigbrotr_store::chain as store_chain;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::fallback;
use bigbrotr_store::disk;
use bigbrotr_store::engines::LastLook;
use bigbrotr_store::governor::{self, Live};
use bigbrotr_store::metrics::StoreMetrics;
use bigbrotr_store::migrations::{
    self as store_migrations, CLICKHOUSE, Files, Migration, Options, POSTGRES,
};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::pg::rows::{self, relay_status};
use bigbrotr_store::testkit::{self, Chains, Manual, TempDb};
use bigbrotr_store::writer::{Ack, ColdBytes, Hot, Lane, Lanes};
use prometheus_client::registry::Registry;
use tokio::sync::oneshot::error::TryRecvError;
use tokio::sync::{Mutex, mpsc, oneshot, watch};

use super::super::StoreIds;
use super::super::admit::{self, Admission, Inbox, one_sink};
use super::super::evidence::Evidence;
use super::super::metrics;
use super::super::rows::{Board, Rows};
use super::*;
use crate::config;
use crate::date::now_ms;

/// A wait on the engines or the relays that passes this is a failure, never a pass.
const DEADLINE: Duration = Duration::from_secs(60);
const DAY_MS: i64 = 86_400_000;

struct Loopback;

/// `Loopback` resolves `r<i>.own.test` to `relay_ip(i)`: one address per relay, as on the network, so that the
/// socket caps of one address hold no relay back when a test runs many.
const OWN_ADDRESS: &str = ".own.test";

/// `Loopback` answers that a name with this end does not exist.
const NO_NAME: &str = ".none.test";

impl Resolve for Loopback {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        if host.ends_with(NO_NAME) {
            return Err(Dns::NoName);
        }
        let own = host
            .strip_suffix(OWN_ADDRESS)
            .and_then(|h| h.strip_prefix('r'))
            .and_then(|i| i.parse().ok())
            .map(relay_ip);
        Ok(vec![IpAddr::V4(own.unwrap_or(Ipv4Addr::LOCALHOST))])
    }
}

/// What an actor told collect about a session: its relay, method, open or final status, and its filter; at its end,
/// when it ended and its counts by reject reason.
#[derive(Debug)]
struct Saw {
    relay: RelayId,
    method: Method,
    status: Status,
    filter: String,
    ended_ms: Option<i64>,
    rejected: BTreeMap<String, u32>,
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

/// The `Shared` of the role on a resolver that answers loopback, with no bandwidth budget.
fn shared(ids: Arc<dyn Ids>, net: &NetMetrics, map: &admit::SharedMap) -> Shared<Loopback> {
    super::super::shared(
        Arc::new(Loopback),
        Guard::default(),
        ids,
        (
            (
                Limits::start(512 << 10),
                Arc::new(KindPolicy::all(Level::Full)),
            ),
            None,
            None,
        ),
        admit::fingerprints(map),
        (
            None,
            Duration::ZERO,
            true,
            bigbrotr_net::neg::ListRoom::of_rest(1 << 30),
        ),
        (Arc::new(TokioClock::default()), net),
    )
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

// Property: past the history guard only the relays above the seen-on-no-other value get `CLOSE`; at the collection
// guard all do; no live socket is held unread meanwhile; on resume each relay subscribes again and asks its gap as
// `req` from the end of its live coverage − 120 s; every session of the run ends in the record. Source of truth:
// docs/spec/flow.md#governor (`no_other_closed`, `closed`, `SeenOnNoOtherHigh` 25%), docs/spec/collect.md#live (rule 4,
// the 120 s margin of the recovery), docs/spec/flow.md#seen-on-no-other; the shares by hand: once both other relays
// read live, the test publishes the same 100 bodies on each, so each body that one makes new the other also gives, and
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

    let writers = db.writers().await;
    let ids: Arc<dyn Ids> = Arc::new(StoreIds {
        block: Mutex::new(writers.live.session_ids()),
    });
    let Chains {
        rows: items,
        mut acks,
        cold,
        run: chain,
        ..
    } = testkit::chains(writers);
    let map = admit::SharedMap::default();
    let shares = Shares::new(
        Sample {
            every: 1,
            floor: 30,
        },
        SAMPLE,
    );
    let mut registry = Registry::default();
    let (want, announcers) = admit::wanted_of(db.store_as("collect").await);
    let (read, listed) = admit::reads_at_start(db.store_as("collect").await);
    let admission = Admission {
        read,
        listed,
        want,
        announcers,
        bounds: admit::Bounds::default(),
        metrics: metrics::register(&mut registry),
        queue_max: fallback::BATCH,
        map: Arc::clone(&map),
        shares: shares.clone(),
        hub: None,
        refused: None,
        board: Board::default(),
        tally: Tally::default(),
        evidence: None,
        provenance: true,
        clock: Arc::new(store_chain::Wall),
        cold,
    };
    let (stage_tx, stage_rx) = mpsc::channel(512);
    let (stopping, stopping_rx) = oneshot::channel();
    let stage = tokio::spawn(admit::stage(
        Inbox::one(stage_rx, stage_tx.clone()),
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
                    ended_ms: None,
                    rejected: BTreeMap::new(),
                }),
                Report::SessionEnd(e) => Some(Saw {
                    relay: e.relay,
                    method: e.method,
                    status: e.status,
                    filter: e.filter.clone(),
                    ended_ms: Some(e.ended_ms),
                    rejected: e.rejected.clone(),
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
                    actor::Stored::default(),
                    shared.clone(),
                    pool.clone(),
                    one_sink(tap.clone()),
                );
                (*id, Acting::with_live(a))
            })
            .collect(),
    ));
    drop(tap);
    let mut steer = Steer::new(
        pool.credit(),
        Pool::new(0, 1, 0).credit(),
        watch::channel(governor::State::START.neg).0,
        Arc::clone(&actors),
        shares.clone(),
        config::COLD_PER_RELAY,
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
                let s = shares.day.lock().unwrap();
                s.ids.values().filter(|f| others.contains(&f.relay)).count()
            };
            let alone = alone(&shares);
            if all == 100
                && others.iter().all(|r| !alone.contains_key(r))
                && shares.above(SEEN_ON_NO_OTHER_HIGH, now_ms()) == only_flood
            {
                break;
            }
            changed(&mut acks).await;
        }
    })
    .await
    .expect("the flooding relay never alone gave more than 25% of the new bodies");

    // `no_other_closed`: the flooding relay closes; no live session of another relay ends.
    let no_other_close_s = now_ms() / 1_000;
    steer.live(Live::NoOtherClosed, now_ms());
    let live_end = |s: &Saw| s.method == Method::Live && s.status != Status::Open;
    let ended = until(
        &mut saw,
        "no_other_closed",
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
        (no_other_close_s - 120..=before_close_s + 1 - 120).contains(&since),
        "the flooding relay asks from {since}: its live coverage ended in [{no_other_close_s}, {before_close_s}]"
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
        watch::channel(governor::State::START.neg).0,
        Arc::default(),
        Shares::default(),
        config::COLD_PER_RELAY,
    );
    wanted.set(800);
    steer.credit(false, None);
    let before = pool.try_take(PoolKind::History, 300).unwrap();

    steer.credit(true, None);
    assert_eq!(pool.credit().get(), 0);
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert_eq!(
        pool.in_use(PoolKind::History),
        300,
        "a permit is never revoked"
    );
    // A tick during the hold: the governor raises its credit, the pool stays at 0.
    wanted.set(1_000);
    steer.credit(true, None);
    assert!(pool.try_take(PoolKind::History, 1).is_none());
    assert_eq!(wanted.get(), 1_000);

    steer.credit(false, None);
    assert_eq!(
        pool.credit().get(),
        1_000,
        "the credit after the hold is the governor's, not a climb from 0"
    );
    drop(before);
    assert!(pool.try_take(PoolKind::History, 1_000).is_some());
}

// Property: the history runner is woken exactly when it may start what it could not before: the credit of the pool
// rises from 0, or `neg` goes to `may_start`; the credit is set by then. Race: a credit that comes, goes and comes
// before the runner looks wakes it once. Restricted: `wanted` above its bound, so the credit comes and `neg` stays
// `hold`; a first tick that is not calm, so `neg` comes and the credit stays 0. Hostile: a cold hold that ends gives
// the credit back between two ticks. Source of truth: docs/spec/flow.md#history-start and #cold-quota (item 1), each
// case worked by hand.
#[test]
fn history_is_woken_when_it_may_start_more() {
    use governor::Neg::{Hold, MayStart};
    let pool = Pool::new(1, 1_000, 1);
    let wanted = Pool::new(0, 1_000, 0).credit();
    let (neg, mut runner) = watch::channel(governor::State::START.neg);
    let steer = Steer::new(
        pool.credit(),
        wanted.clone(),
        neg,
        Arc::default(),
        Shares::default(),
        config::COLD_PER_RELAY,
    );
    // What comes before the runner looks, each as the governor's credit, whether the cold total holds, and the `neg` of
    // a tick; then whether the runner is woken, and the credit that it finds.
    type Change = (u64, bool, Option<governor::Neg>);
    let cases: [(&str, &[Change], bool, u64); 12] = [
        (
            "no read of the engines",
            &[(0, false, Some(Hold))],
            false,
            0,
        ),
        (
            "a first tick that is not calm",
            &[(0, false, Some(MayStart))],
            true,
            0,
        ),
        ("the credit comes", &[(50, false, Some(MayStart))], true, 50),
        (
            "the credit grows",
            &[(100, false, Some(MayStart))],
            false,
            100,
        ),
        ("both go", &[(0, false, Some(Hold))], false, 0),
        (
            "the credit comes, `wanted` holds",
            &[(50, false, Some(Hold))],
            true,
            50,
        ),
        (
            "`wanted` is under its bound",
            &[(50, false, Some(MayStart))],
            true,
            50,
        ),
        ("a cold hold", &[(50, true, None)], false, 0),
        (
            "a tick in the hold",
            &[(100, true, Some(MayStart))],
            false,
            0,
        ),
        ("the hold ends", &[(100, false, None)], true, 100),
        (
            "the credit goes, comes, goes and comes",
            &[
                (0, false, Some(Hold)),
                (50, false, Some(MayStart)),
                (50, true, None),
                (50, false, None),
            ],
            true,
            50,
        ),
        ("`neg` stops", &[(50, false, Some(Hold))], false, 50),
    ];
    for (case, changes, woken, credit) in cases {
        for &(credit, hold, neg) in changes {
            wanted.set(credit);
            steer.credit(hold, neg);
        }
        assert_eq!(runner.has_changed().unwrap(), woken, "{case}");
        assert_eq!(pool.credit().get(), credit, "{case}");
        runner.mark_unchanged();
    }
}

/// The id of number `n`: distinct for each `n`.
fn id(n: u64) -> EventId {
    let mut b = [0; 32];
    b[..8].copy_from_slice(&n.to_le_bytes());
    EventId(b)
}

const NEW: New = New {
    created_at: 0,
    unsure: false,
};

/// The sampled ids of `shares` whose first relay is still alone on them, by relay.
fn alone(shares: &Shares) -> HashMap<RelayId, usize> {
    let s = shares.day.lock().unwrap();
    let mut out = HashMap::new();
    for f in s.ids.values().filter(|f| f.alone) {
        *out.entry(f.relay).or_default() += 1;
    }
    out
}

// Property: the share counts only the bodies of a relay that no other relay gave: a relay whose live bodies a second
// relay also sends, by any method and verdict, is not above the value, while a relay that floods bodies of its own
// is; a second copy from the same relay changes nothing; history bodies are in no share. Source of truth:
// docs/spec/flow.md#seen-on-no-other with the sample of the spec (1 in 64, floor 1,000); the counts by hand: relay 1
// makes 60,000 bodies new and relay 2 sends each of them, relay 3 makes 40,000 new alone, so relay 3 holds 40% and
// relay 1 0% (by the first copy, relay 1 would hold 60%). Hostile: the flooding relay; it also sends each body twice.
#[test]
fn no_other_counts_only_this_relay() {
    let shares = Shares::default();
    let now = 1_000 * 3_600_000;
    let methods = [Method::Live, Method::Req, Method::Neg];
    for n in 0..60_000 {
        shares.copy(RelayId(1), &id(n), Method::Live, Some(NEW), now);
        let by = methods[usize::try_from(n % 3).unwrap()];
        shares.copy(RelayId(2), &id(n), by, None, now);
    }
    for n in 60_000..100_000 {
        shares.copy(RelayId(3), &id(n), Method::Live, Some(NEW), now);
        shares.copy(RelayId(3), &id(n), Method::Live, None, now);
    }
    // History bodies: new, but by `req`, so in no share and not in the sample's total.
    for n in 100_000..200_000 {
        shares.copy(RelayId(4), &id(n), Method::Req, Some(NEW), now);
    }
    let sampled = shares.day.lock().unwrap().ids.len();
    // 100,000 / 64 = 1,562; 6 standard deviations either way.
    assert!((1_330..=1_800).contains(&sampled), "{sampled} ids sampled");
    assert_eq!(
        shares.above(SEEN_ON_NO_OTHER_HIGH, now),
        [RelayId(3)].into(),
        "only the relay alone on its bodies is above 25%"
    );
    assert!(!alone(&shares).contains_key(&RelayId(1)));
}

// Property: an event that the record already has is in no share, once the chain has read its key. A body that a copy made
// new stays, also when its id comes as unsure again after the dedupe map lost it: its first relay is only no longer
// alone on it. Source of truth: docs/spec/flow.md#seen-on-no-other; the counts by hand, in both spans.
#[test]
fn a_stored_event_is_in_no_share() {
    let every = Sample { every: 1, floor: 1 };
    let shares = Shares::new(every, every);
    let now = 1_000 * 3_600_000;
    let created_at = u64::try_from(now / 1_000).unwrap();
    let new = |unsure| Some(New { created_at, unsure });
    let live = |relay, n, unsure| {
        shares.copy(RelayId(relay), &id(n), Method::Live, new(unsure), now);
    };
    let of = |relay| {
        [shares.of(now), shares.week(now)]
            .map(|s| s.unwrap().get(&RelayId(relay)).copied().unwrap_or(0.0))
    };
    // Relay 1 sends 4 events that no map knows, relay 2 makes 4 new.
    (0..4).for_each(|n| live(1, n, true));
    (4..8).for_each(|n| live(2, n, false));
    assert_eq!((of(1), of(2)), ([0.5; 2], [0.5; 2]));
    // Three of relay 1's were stored, one of them also given by relay 3 meanwhile; the fourth is new.
    shares.copy(RelayId(3), &id(0), Method::Req, None, now);
    let read: Vec<_> = (0..4).map(|n| (id(n), n < 3)).collect();
    shares.read(&read);
    assert_eq!((of(1), of(2)), ([0.2; 2], [0.8; 2]), "1 and 4 of 5");
    // The map lost two ids: relay 1 sends its own again, and relay 3 one of relay 2.
    live(1, 3, true);
    live(3, 4, true);
    shares.read(&[(id(3), true), (id(4), true)]);
    assert_eq!((of(1), of(2)), ([0.2; 2], [0.6; 2]), "1 and 3 of 5");
}

// Property: below the floor of sampled ids no relay has a share, even one alone on every body; at the floor it has.
// The key of each process draws its own sample. Source of truth: docs/spec/flow.md#seen-on-no-other (fewer than 1,000
// sampled ids: no share; a hash under a key of the process); the counts by hand.
#[test]
fn no_other_floor_and_key() {
    let now = 1_000 * 3_600_000;
    let shares = Shares::default();
    // 30,000 / 64 = 469 sampled ids, far under 1,000.
    for n in 0..30_000 {
        shares.copy(RelayId(1), &id(n), Method::Live, Some(NEW), now);
    }
    assert!(shares.above(SEEN_ON_NO_OTHER_HIGH, now).is_empty());
    let few = Shares::new(
        Sample {
            every: 1,
            floor: 10,
        },
        SAMPLE,
    );
    for n in 0..9 {
        few.copy(RelayId(1), &id(n), Method::Live, Some(NEW), now);
    }
    assert!(
        few.above(SEEN_ON_NO_OTHER_HIGH, now).is_empty(),
        "9 ids of 10"
    );
    few.copy(RelayId(1), &id(9), Method::Live, Some(NEW), now);
    assert_eq!(few.above(SEEN_ON_NO_OTHER_HIGH, now), [RelayId(1)].into());
    // Two processes sample other ids: a relay cannot learn the sample of one from another.
    let other = Shares::default();
    for n in 0..30_000 {
        other.copy(RelayId(1), &id(n), Method::Live, Some(NEW), now);
    }
    let (a, b) = (shares.day.lock().unwrap(), other.day.lock().unwrap());
    let both = a.ids.keys().filter(|k| b.ids.contains_key(k)).count();
    // Independent samples share about 469 / 64 = 7 ids.
    assert!(both < 60, "{both} ids in both samples");
}

// Property: the share covers the last 24 h: an hour older than 24 h leaves the sum and its ids leave the sample, so a
// copy that comes later changes no share; a relay at exactly the value is not above it. Source of truth:
// docs/spec/flow.md#seen-on-no-other (the last 24 h, hourly buckets), docs/spec/flow.md#alerts (more than 25%); the
// counts by hand.
#[test]
fn no_other_of_the_last_24_hours() {
    let shares = Shares::new(Sample { every: 1, floor: 1 }, SAMPLE);
    let hour = 3_600_000;
    let start = 1_000 * hour;
    for n in 0..6 {
        shares.copy(RelayId(1), &id(n), Method::Live, Some(NEW), start);
    }
    for n in 6..8 {
        shares.copy(RelayId(2), &id(n), Method::Live, Some(NEW), start + hour);
        shares.copy(
            RelayId(3),
            &id(n + 2),
            Method::Live,
            Some(NEW),
            start + hour,
        );
    }
    // 6, 2, 2 of 10: only relay 1 is above 25%.
    assert_eq!(
        shares.above(SEEN_ON_NO_OTHER_HIGH, start + hour),
        [RelayId(1)].into()
    );
    // Since its first copy, however far it is; the floor of this sample is 1 id.
    let sample = |ms: i64| shares.sample(ms);
    let since = |enough| NoOther {
        since_ms: start,
        enough,
    };
    assert_eq!(sample(start + hour), since(true));
    // 24 h after the first hour it leaves: 2 and 2 of 4 are 50% each.
    assert_eq!(
        shares.above(SEEN_ON_NO_OTHER_HIGH, start + 24 * hour),
        [RelayId(2), RelayId(3)].into()
    );
    // A live body of the next hour drops the ids of the first one from the sample.
    shares.copy(
        RelayId(5),
        &id(11),
        Method::Live,
        Some(NEW),
        start + 24 * hour,
    );
    assert_eq!(shares.day.lock().unwrap().ids.len(), 5);
    // No live body for a day: under the floor, and still since the same time.
    assert_eq!(shares.sample(start + 48 * hour), since(false));
    // One of 4 is exactly 25%: not above.
    let even = Shares::new(Sample { every: 1, floor: 1 }, SAMPLE);
    for r in 1..=4 {
        even.copy(
            RelayId(r),
            &id(u64::from(r)),
            Method::Live,
            Some(NEW),
            start,
        );
    }
    assert!(even.above(SEEN_ON_NO_OTHER_HIGH, start).is_empty());
    let empty = Shares::default();
    assert!(empty.above(SEEN_ON_NO_OTHER_HIGH, start).is_empty());
    // With no copy, since its first tick.
    for now in [start, start + hour] {
        assert_eq!(empty.sample(now), since(false));
    }
}

// Property: the share of the 7 days counts the bodies created in those 7 days, by whatever method they came: a relay
// with no live socket has a share; an older body counts for nobody, so the relay whose history is read first gains
// nothing; a copy of another relay ends the share of that body; what arrived 7 days ago leaves the sum; and under 1,000
// sampled ids no relay has a share. Source of truth: docs/spec/collect.md#relays, rule 2 (the copies that no other
// collected relay sent in the last 7 days); the counts by hand. Hostile: a relay that floods its own history of a year
// ago.
#[test]
fn share_of_the_last_7_days() {
    let (hour, day) = (3_600_000, 86_400_000);
    let now = 20_000 * day;
    let s = |ms: i64| {
        Some(New {
            created_at: u64::try_from(ms / 1_000).unwrap(),
            unsure: false,
        })
    };
    let shares = Shares::new(SAMPLE, Sample { every: 1, floor: 1 });
    for n in 0..6 {
        shares.copy(RelayId(1), &id(n), Method::Req, s(now - 6 * day), now);
    }
    for n in 6..10 {
        shares.copy(RelayId(2), &id(n), Method::Live, s(now), now);
    }
    // Relay 3 gives two of relay 1's; its own are a year old, and one is exactly 7 days old.
    for n in 0..2 {
        shares.copy(RelayId(3), &id(n), Method::Neg, None, now);
    }
    for n in 100..200 {
        shares.copy(RelayId(3), &id(n), Method::Req, s(now - 365 * day), now);
    }
    shares.copy(RelayId(3), &id(200), Method::Req, s(now - 7 * day), now);
    let want = HashMap::from([(RelayId(1), 0.4), (RelayId(2), 0.4)]);
    assert_eq!(shares.week(now), Some(want));
    // Parts of 6 h: the part of `now` is in the sum for 27 more and leaves with the 28th.
    let last = now + 7 * day - 6 * hour;
    assert!(shares.week(last).unwrap().contains_key(&RelayId(1)));
    assert_eq!(shares.week(now + 7 * day), None, "nothing in 7 days");

    let few = Shares::default();
    for n in 0..100_000 {
        few.copy(RelayId(1), &id(n), Method::Req, s(now), now);
    }
    // 100,000 / 512 = 195 sampled ids, far under 1,000.
    assert_eq!(few.week(now), None);
}

/// Session ids from a counter: no PostgreSQL connection, so an actor opens its sessions while PostgreSQL refuses
/// connections. Two roles of one test count from other values.
struct Counter(AtomicU64);

impl Counter {
    fn from(first: u64) -> Arc<dyn Ids> {
        Arc::new(Counter(AtomicU64::new(first)))
    }
}

impl Ids for Counter {
    fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
        Box::pin(async move { SessionId(self.0.fetch_add(1, Ordering::Relaxed) + 1) })
    }
}

/// A clock that runs as tokio's, from `base_ms` on, and that the test moves forward: `now` and `unix_ms` jump by the
/// move, and each sleep that the move passes ends at once. While halted it runs only by the moves of the test, so a
/// check holds at a fixed time of the actors.
#[derive(Clone)]
struct Moved(Arc<Moving>);

struct Moving {
    start: tokio::time::Instant,
    base_ms: i64,
    moved: watch::Sender<Duration>,
    halted: std::sync::Mutex<Halted>,
}

/// The tokio time at which the clock halted, if it is halted, and the tokio time of the halts before, which the
/// clock does not count.
#[derive(Default)]
struct Halted {
    since: Option<Duration>,
    before: Duration,
}

impl Moved {
    fn new(base_ms: i64) -> Moved {
        Moved(Arc::new(Moving {
            start: tokio::time::Instant::now(),
            base_ms,
            moved: watch::channel(Duration::ZERO).0,
            halted: std::sync::Mutex::default(),
        }))
    }

    fn forward(&self, by: Duration) {
        self.0.moved.send_modify(|m| *m += by);
    }

    /// Moves the clock to `unix_ms`, which is ahead of it.
    fn forward_to(&self, unix_ms: i64) {
        let by = u64::try_from(unix_ms - self.unix_ms()).unwrap();
        self.forward(Duration::from_millis(by));
    }

    fn halt(&self) {
        let mut h = self.0.halted.lock().unwrap();
        h.since.get_or_insert(self.0.start.elapsed());
    }

    /// The clock runs again from the time at which it halted.
    fn resume(&self) {
        let mut h = self.0.halted.lock().unwrap();
        if let Some(since) = h.since.take() {
            h.before += self.0.start.elapsed() - since;
        }
    }

    /// The table of the actors on this clock, and the clock.
    fn wiring(&self) -> Option<(Table, Arc<dyn Clock>)> {
        let clock: Arc<dyn Clock> = Arc::new(self.clone());
        Some((
            Table::new(Arc::clone(&clock), &NetMetrics::default()),
            clock,
        ))
    }
}

impl Clock for Moved {
    fn now(&self) -> Duration {
        let h = self.0.halted.lock().unwrap();
        let ran = h.since.unwrap_or_else(|| self.0.start.elapsed()) - h.before;
        ran + *self.0.moved.borrow()
    }

    fn unix_ms(&self) -> i64 {
        self.0.base_ms + i64::try_from(self.now().as_millis()).unwrap()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let (clock, until) = (self.clone(), self.now() + wait);
        Box::pin(async move {
            let mut moved = clock.0.moved.subscribe();
            loop {
                let now = clock.now();
                if now >= until {
                    return;
                }
                tokio::select! {
                    () = tokio::time::sleep(until - now) => {}
                    _ = moved.changed() => {}
                }
            }
        })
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

/// How often a wait on a fact that sends no event (a row, a snapshot, a lock) reads it again.
const POLL: Duration = Duration::from_millis(20);

/// Reads `probe` until it holds; a fact that does not come within `DEADLINE` fails the test.
async fn reached<F, Fut>(what: &str, mut probe: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let first = tokio::time::Instant::now();
    while !probe().await {
        assert!(first.elapsed() < DEADLINE, "not reached: {what}");
        tokio::time::sleep(POLL).await;
    }
}

/// The tap of the actors: every report goes on to the stage; the session reports are told to the test too. With
/// `checks`, the tap answers each spot check step of a REQ walk with no ids, so the walk goes on: the runner of the
/// role asks ids, and this harness has no runner.
fn tap(
    stage: mpsc::Sender<Report>,
    checks: Option<Actors>,
) -> (
    mpsc::Sender<Report>,
    mpsc::UnboundedReceiver<Saw>,
    tokio::task::JoinHandle<()>,
) {
    let (tap, mut tapped) = mpsc::channel::<Report>(512);
    let (saw_tx, saw) = mpsc::unbounded_channel();
    let forward = tokio::spawn(async move {
        let mut relay_of = HashMap::new();
        while let Some(r) = tapped.recv().await {
            if let Some(actors) = &checks {
                match &r {
                    Report::SessionOpen(o) => {
                        relay_of.insert(o.session, o.relay);
                    }
                    Report::Checkpoint { session, .. } => {
                        if let Some(r) = relay_of.get(session)
                            && let Some(a) = read_actors(actors).get(r)
                        {
                            a.check(*session, Vec::new());
                        }
                    }
                    _ => {}
                }
            }
            let s = match &r {
                Report::SessionOpen(o) => Some(Saw {
                    relay: o.relay,
                    method: o.method,
                    status: Status::Open,
                    filter: o.filter.clone(),
                    ended_ms: None,
                    rejected: BTreeMap::new(),
                }),
                Report::SessionEnd(e) => Some(Saw {
                    relay: e.relay,
                    method: e.method,
                    status: e.status,
                    filter: e.filter.clone(),
                    ended_ms: Some(e.ended_ms),
                    rejected: e.rejected.clone(),
                }),
                _ => None,
            };
            if let Some(s) = s {
                let _ = saw_tx.send(s);
            }
            if stage.send(r).await.is_err() {
                return;
            }
        }
    });
    (tap, saw, forward)
}

/// The parts of the role that the governor and the relay status rows need, wired as `collect::run` wires them: the
/// chain of the writer, the admission stage as the SQL user `collect`, actors on one `Shared` of `collect::shared`
/// behind the tap, and the flow of `governed_flow` with its rows, on the ticks of the test.
struct Role {
    shared: Shared<Loopback>,
    pool: Pool,
    actors: Actors,
    board: Board,
    tap: mpsc::Sender<Report>,
    /// The report channel of the stage behind the tap: while a test holds a place on it the stage does not tick
    /// (`admit::stage`). Weak, so the channel closes at the stop.
    stage_in: mpsc::WeakSender<Report>,
    saw: mpsc::UnboundedReceiver<Saw>,
    times: mpsc::Sender<SystemTime>,
    ticked: mpsc::UnboundedReceiver<()>,
    /// The end of the write of the relay rows of each tick.
    wrote: watch::Receiver<Option<SystemTime>>,
    flow: tokio::task::JoinHandle<(Writing, Result<Schema, std::borrow::Cow<'static, str>>)>,
    /// What the flow asks of the role at a read of the schema lock: the pause, or the end with no clean stop.
    asked: oneshot::Receiver<Asked>,
    /// The chain of each lane in flight, as its writer publishes it.
    running: Lanes<watch::Receiver<Option<SystemTime>>>,
    /// The cold bytes, as each writer publishes them to the rows.
    cold: Lanes<watch::Receiver<ColdBytes>>,
    acks: Lanes<watch::Receiver<Option<Ack>>>,
    /// The dedupe map of the stage and the actors.
    map: admit::SharedMap,
    /// The tally of the stage summary, as the stage and the flow feed it.
    tally: Tally,
    /// The store metrics of the flow, as the role serves them.
    store_metrics: StoreMetrics,
    /// The gauges that the tick sets, as the role serves them.
    gauges: CollectMetrics,
    /// The governor's `neg`, as the flow gives it to the history runner.
    neg: watch::Receiver<governor::Neg>,
    stopping: oneshot::Sender<()>,
    forward: tokio::task::JoinHandle<()>,
    stage: tokio::task::JoinHandle<()>,
    chain: tokio::task::JoinHandle<Result<(), bigbrotr_store::Error>>,
}

/// What a test sets in the chains of `Role::start_with`.
type Clocks = Lanes<Arc<dyn store_chain::Clock>>;

fn wall() -> Clocks {
    Lanes {
        live: Arc::new(store_chain::Wall),
        bulk: Arc::new(testkit::Short(Lane::Bulk)),
    }
}

/// `clock` for the chain of live; history seals no epoch before the end of its input.
fn live_on(clock: &Manual) -> Clocks {
    Lanes {
        live: Arc::new(clock.clone()),
        bulk: Arc::new(Manual::new(clock.now())),
    }
}

/// `clock` for the chain of history.
fn history_on(clock: &Manual) -> Clocks {
    Lanes {
        live: Arc::new(store_chain::Wall),
        bulk: Arc::new(clock.clone()),
    }
}

struct Wiring {
    /// The hot months of the chain; the other months wait as cold rows.
    hot: Hot,
    /// The cold quota of each lane.
    cold_quota: u64,
    /// The part of it that stops the work of the lane for one relay.
    cold_per_relay: u64,
    /// The clock of the chain of each lane: a test that moves one leaves the other alone.
    clock: Clocks,
    /// The clock of the admission stage: its ticks, the expiry of the dedupe map, the times of the tally.
    stage: Arc<dyn store_chain::Clock>,
    /// The tap answers each spot check step with no ids (`tap`).
    checks: bool,
    /// The dial table of the actors, for its CDN ranges, and the clock of the actors, of that table and of the
    /// `live` rows; `None`: those of the role.
    table: Option<(Table, Arc<dyn bigbrotr_net::addr::Clock>)>,
}

impl Role {
    /// `hot`: the hot months of the chain; the other months wait as cold rows, those of history until the stop. The
    /// chain has the largest cold quota and, but for that, the wall clock.
    async fn start(db: &TempDb, ids: Arc<dyn Ids>, limits: governor::Limits, hot: Hot) -> Role {
        let wiring = Wiring {
            hot,
            cold_quota: store_chain::COLD_QUOTA_MAX,
            cold_per_relay: config::COLD_PER_RELAY,
            clock: match hot {
                Hot::Every => wall(),
                // An epoch of history takes cold rows also before they are due (docs/spec/flow.md#epoch, "Hot and cold
                // months"), so under a clock that runs they can be gone at each look.
                Hot::Recent => history_on(&Manual::new(now_ms())),
            },
            stage: Arc::new(store_chain::Wall),
            checks: false,
            table: None,
        };
        Role::start_with(db, ids, limits, wiring).await
    }

    async fn start_with(
        db: &TempDb,
        ids: Arc<dyn Ids>,
        limits: governor::Limits,
        wiring: Wiring,
    ) -> Role {
        Role::start_on(db, &db.postgres_url(), DEADLINE, ids, limits, wiring).await
    }

    /// `pg`: the URL of every PostgreSQL connection of the role; `away`: the longest time without its schema lock.
    async fn start_on(
        db: &TempDb,
        pg: &str,
        away: Duration,
        ids: Arc<dyn Ids>,
        limits: governor::Limits,
        wiring: Wiring,
    ) -> Role {
        let store = Arc::new(db.store_on("collect", pg).await);
        let inputs = |lane| store_chain::Inputs {
            hot: wiring.hot,
            cold_quota: wiring.cold_quota,
            clock: Arc::clone(wiring.clock.of(lane)),
        };
        let mut writers = db.writers_on(&store).await;
        writers.live = writers.live.with_inputs(inputs(Lane::Live));
        writers.bulk = writers.bulk.with_inputs(inputs(Lane::Bulk));
        let out = ChainOut::of(&writers, wiring.cold_per_relay);
        let Chains {
            rows: items,
            acks,
            cold,
            run: chain,
            ..
        } = testkit::chains(writers);
        let running = out.running.clone();
        let map = admit::SharedMap::default();
        let shares = Shares::default();
        let (refused, refused_rx) = mpsc::unbounded_channel();
        let board = Board::default();
        let mut registry = Registry::default();
        let tally = Tally::default();
        let net = NetMetrics::default();
        let mut shared = shared(ids, &net, &map);
        if let Some((table, clock)) = wiring.table {
            (shared.table, shared.clock) = (table, clock);
        }
        let (want, announcers) = admit::wanted_of(db.store_on("collect", pg).await);
        let (read, listed) = admit::reads_at_start(db.store_on("collect", pg).await);
        let admission = Admission {
            read,
            listed,
            want,
            announcers,
            bounds: admit::Bounds::default(),
            metrics: metrics::register(&mut registry),
            queue_max: fallback::BATCH,
            map: Arc::clone(&map),
            shares: shares.clone(),
            hub: None,
            refused: Some(refused),
            board: board.clone(),
            tally: tally.clone(),
            evidence: Some(Evidence::new(
                shared.table.clone(),
                Arc::clone(&shared.clock),
            )),
            provenance: true,
            clock: wiring.stage,
            cold: cold.clone(),
        };
        let (stage_tx, stage_rx) = mpsc::channel(512);
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(admit::stage(
            Inbox::one(stage_rx, stage_tx.clone()),
            items,
            acks.clone(),
            admission,
            stopping_rx,
        ));
        let actors: Actors = Arc::default();
        let stage_in = stage_tx.downgrade();
        let (tap, saw, forward) = tap(stage_tx, wiring.checks.then(|| Arc::clone(&actors)));
        let pool = Pool::new(64 << 20, limits.max, 64 << 20);
        let lock = SchemaLock::shared(&store, super::ROLE)
            .await
            .unwrap()
            .unwrap();
        let (ask, asked) = oneshot::channel();
        let mut schema = Schema::new(lock, ask);
        schema.away = away;
        let rows = Rows::start(
            Coordination::connect(pg).await.unwrap(),
            (shared.table.clone(), shared.asks.clone()),
            board.clone(),
            Arc::clone(&actors),
            shares.clone(),
            out.cold.clone(),
        )
        .await;
        let (neg_tx, neg) = watch::channel(governor::State::START.neg);
        let store_metrics = StoreMetrics::default();
        let gauges = CollectMetrics::default();
        let flow = super::super::governed_flow(
            (limits, governor::WANTED_MAX),
            Arc::clone(&actors),
            shares,
            (out, neg_tx),
            (rows, refused_rx),
            &store_metrics,
            Summary {
                tally: tally.clone(),
                pool: pool.clone(),
                net: net.clone(),
                map: Arc::clone(&map),
                account: Account::default(),
                gauges: gauges.clone(),
                verify: shared.verify.clone(),
            },
        );
        let (times, times_rx) = mpsc::channel(1);
        let (done, ticked) = mpsc::unbounded_channel();
        let wrote = flow.rows.done();
        let flow = tokio::spawn(flow.run(
            db.store_on("collect", pg).await,
            schema,
            Steps {
                times: times_rx,
                done,
                received: false,
            },
        ));
        Role {
            shared,
            pool,
            actors,
            board,
            tap,
            stage_in,
            saw,
            times,
            ticked,
            wrote,
            flow,
            asked,
            running,
            cold,
            acks,
            map,
            tally,
            store_metrics,
            gauges,
            neg,
            stopping,
            forward,
            stage,
            chain,
        }
    }

    /// The actor of `relay`, as the role starts one, with no host id: its connections give no `checks` row.
    fn spawn(&self, relay: RelayId, url: &RelayUrl) {
        self.spawn_on(relay, url, 0);
    }

    /// The actor of `relay` on the registry host `host`, as the role starts one.
    fn spawn_on(&self, relay: RelayId, url: &RelayUrl, host: u32) {
        self.spawn_from(relay, url, host, actor::Stored::default());
    }

    /// `spawn_on` with what the rows hold of the relay.
    fn spawn_from(&self, relay: RelayId, url: &RelayUrl, host: u32, stored: actor::Stored) {
        self.board.add(relay, url.clone(), host);
        let a = actor::spawn(
            relay,
            url.clone(),
            stored,
            self.shared.clone(),
            self.pool.clone(),
            one_sink(self.tap.clone()),
        );
        self.actors
            .write()
            .unwrap()
            .insert(relay, Acting::with_live(a));
    }

    fn status(&self, relay: RelayId) -> net_status::Status {
        read_actors(&self.actors)[&relay].status()
    }

    fn snapshots(&self) -> BTreeMap<RelayId, net_status::Status> {
        read_actors(&self.actors)
            .iter()
            .map(|(r, a)| (*r, a.status()))
            .collect()
    }

    /// One tick at `at`, to its end and that of the write of its relay rows.
    async fn tick(&mut self, at: SystemTime) {
        self.wrote.mark_unchanged();
        self.heartbeat(at).await;
        tokio::time::timeout(DEADLINE, self.wrote.changed())
            .await
            .expect("the relay rows of the tick were not written in time")
            .unwrap();
    }

    /// One tick at `at`, to its end: the write of its relay rows can go on.
    async fn heartbeat(&mut self, at: SystemTime) {
        self.times.send(at).await.unwrap();
        tokio::time::timeout(DEADLINE, self.ticked.recv())
            .await
            .expect("the tick did not end in time")
            .unwrap();
    }

    /// One try of a tick at `at` that no other test on the shared engine moved: the credit before it and the
    /// `governor` row after it, or `None`. Delayed inserts and the merge pool are read on the whole server, so a try
    /// that saw delayed inserts, a merge pool at or above the calm bound 0.7 of docs/spec/flow.md#governor, or no
    /// reading of the engine is `None`; it may have halved the credit.
    async fn try_alone(
        &mut self,
        db: &TempDb,
        at: SystemTime,
    ) -> Option<(i64, rows::governor::Governor)> {
        let before = rows::governor::read(db.postgres()).await.unwrap();
        self.tick(at).await;
        let after = rows::governor::read(db.postgres()).await.unwrap()?;
        // The first reading of the engine is only the base of the count: the row has none.
        let delayed = after.stages["store"]
            .get("delayed_inserts")
            .and_then(serde_json::Value::as_u64);
        let counted = delayed == Some(0) || (before.is_none() && delayed.is_none());
        // No row before: the credit of a start.
        (counted && after.m.is_some_and(|m| m < 0.7))
            .then(|| (before.map_or(0, |b| b.credit), after))
    }

    /// `try_alone` at `at` until a try sees no other test. Only for a tick whose chain signal comes again (no epoch
    /// ended since the tick before), and judged from the credit before its last try: the tries before may have halved
    /// it.
    async fn tick_alone(&mut self, db: &TempDb, at: SystemTime) -> (i64, rows::governor::Governor) {
        let first = tokio::time::Instant::now();
        loop {
            if let Some(alone) = self.try_alone(db, at).await {
                return alone;
            }
            assert!(
                first.elapsed() < DEADLINE,
                "every tick at {at:?} saw another test"
            );
        }
    }

    /// Takes session reports until one of a live session of `relay` with `status` comes.
    async fn live(&mut self, relay: RelayId, status: Status) {
        until(
            &mut self.saw,
            "a live session report",
            |s| s.relay == relay && s.method == Method::Live && s.status == status,
            |_| false,
        )
        .await;
    }

    /// The clean stop of the role at the wall clock (`stop_at`).
    async fn stop(self) -> BTreeMap<RelayId, net_status::Status> {
        self.stop_at(SystemTime::now()).await
    }

    /// The clean stop of the role, in the order of `collect::run`: the governor first, then the actors, the stage and
    /// the chain, then the rows write the last snapshot of each actor at `at`. Returns those snapshots.
    async fn stop_at(self, at: SystemTime) -> BTreeMap<RelayId, net_status::Status> {
        let Role {
            actors,
            tap,
            times,
            flow,
            stopping,
            forward,
            stage,
            chain,
            ..
        } = self;
        drop(times);
        let (rows, schema) = flow.await.unwrap();
        let _ = stopping.send(());
        let actors = std::mem::take(&mut *actors.write().unwrap());
        for a in actors.values() {
            a.stop(Stop::Clean);
        }
        let mut last = BTreeMap::new();
        for (relay, a) in actors {
            last.insert(relay, a.join().await);
        }
        drop(tap);
        forward.await.unwrap();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
        rows.last(at, last.clone().into_iter().collect()).await;
        // As the role: after the last epoch. A lock lost with its connection is released already.
        if let Ok(schema) = schema {
            let _ = schema.release().await;
        }
        last
    }
}

/// Governor limits under which every tick of an idle test database is calm: no disk guard, 1 MiB of credit.
fn calm() -> governor::Limits {
    governor::Limits {
        max: 1 << 20,
        disk_free_min: disk::DiskFreeMin::Bytes(0),
        transfer_per_month: 0,
    }
}

fn wall_s() -> u64 {
    u64::try_from(now_ms() / 1_000).unwrap()
}

fn row_of(rows: &[relay_status::Listed], relay: RelayId) -> relay_status::RelayStatus {
    rows.iter()
        .find(|l| l.row.tick.relay == i32::try_from(relay.0).unwrap())
        .unwrap_or_else(|| panic!("no relay_status row of {relay:?}"))
        .row
        .clone()
}

/// The end of the host pause in the row of `relay`; `None` also for a relay with no row.
fn pause_of(rows: &[relay_status::Listed], relay: RelayId) -> Option<SystemTime> {
    rows.iter()
        .find(|l| l.row.tick.relay == i32::try_from(relay.0).unwrap())
        .and_then(|l| l.row.refused_until)
}

async fn status_rows(db: &TempDb) -> Vec<relay_status::Listed> {
    relay_status::list(db.postgres()).await.unwrap()
}

fn at_ms(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// The tick columns that a snapshot gives, mapped by hand from the column meanings of docs/spec/data.md#postgresql
/// (`relay_status`) and the names of docs/spec/census.md#check-result.
fn from_snapshot(s: &net_status::Status) -> Vec<String> {
    let socket = match s.socket {
        net_status::Socket::Probe => "probe",
        net_status::Socket::Connected => "connected",
        net_status::Socket::Backoff => "backoff",
        net_status::Socket::Refused => "refused",
        net_status::Socket::Spent => "spent",
        net_status::Socket::Revisit => "revisit",
    };
    // Each replay relay of the test answers: the words of a failure and a refusal are a case of `rows::tests`.
    let outcome = match s.outcome {
        None => "none".to_owned(),
        Some(net_status::Outcome::Answered) => "answered".to_owned(),
        Some(other) => panic!("a replay relay did not answer: {other:?}"),
    };
    vec![
        socket.to_owned(),
        outcome,
        format!("{:?}", s.outcome_at_ms.map(at_ms)),
        s.failed_run.to_string(),
        s.attempts.to_string(),
        format!("{:?}", s.next_attempt_ms.map(at_ms)),
        format!("{:?}", s.live_event_at_ms.map(at_ms)),
        // The columns are `real`: the nearest f32, as PostgreSQL stores it.
        format!("{:.3}", f32_of(s.live_rate)),
        format!("{:.3}", f32_of(s.bucket)),
        s.read_pause.as_millis().to_string(),
        s.credit_bytes.to_string(),
        s.served_today.to_string(),
        s.silence_closes.to_string(),
    ]
}

#[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
fn f32_of(x: f64) -> f32 {
    x as f32
}

/// The same columns as a row holds them.
fn from_row(t: &relay_status::Tick) -> Vec<String> {
    let outcome = match (t.outcome, &t.outcome_reason) {
        (None, None) => "none".to_owned(),
        (Some(o), None) => o.as_str().to_owned(),
        (o, Some(r)) => format!("{o:?} {r}"),
    };
    vec![
        t.socket.as_str().to_owned(),
        outcome,
        format!("{:?}", t.outcome_at),
        t.failed_run.to_string(),
        t.attempts.to_string(),
        format!("{:?}", t.next_attempt),
        format!("{:?}", t.live_event_at),
        format!("{:.3}", t.live_rate.unwrap()),
        format!("{:.3}", t.bucket.unwrap()),
        t.read_pause_ms.unwrap().to_string(),
        t.credit_bytes.unwrap().to_string(),
        t.served_today.unwrap().to_string(),
        t.silence_closes.unwrap().to_string(),
    ]
}

// Property: the governor of collect closes every live subscription at the collection guard, reading the engines as
// the SQL user `collect`; after PostgreSQL ends its connections and takes no new one for two ticks, the first tick
// after writes the row again. The history runner gets the governor's `neg` of each tick: `hold` before the first,
// `may_start` with no `wanted` row, `hold` at a tick that cannot read PostgreSQL, `may_start` again after it. The
// connection of the schema lock ends with the others: the ticks go on while the lock is taken again, and nothing asks
// the role to end. Source of truth: docs/spec/flow.md#governor (the collection guard closes every live
// subscription; the row every tick), docs/spec/flow.md#neg (`hold` after a start until the first read and after a tick
// that cannot read the engines), docs/spec/deploy.md#upgrade (a hold lost by a restart is taken again); the guard of a
// free space below `disk_free_min` = 1 EiB by hand; pg_locks. Hostile: PostgreSQL ends the connections of the
// governor; restricted: the user `collect`.
#[tokio::test]
async fn governor_row_after_a_postgres_restart() {
    let db = TempDb::new().await;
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
    let limits = governor::Limits {
        max: 1 << 20,
        disk_free_min: disk::DiskFreeMin::Bytes(1 << 60),
        transfer_per_month: 0,
    };
    let mut role = Role::start(&db, Counter::from(0), limits, Hot::Every).await;
    let (relay, url) = &relays[0];
    role.spawn(*relay, url);
    role.live(*relay, Status::Open).await;
    // The test's own connection: the terminate below spares it.
    let row_at = async || {
        rows::governor::read(db.postgres())
            .await
            .unwrap()
            .map(|g| (g.at, g.live))
    };
    let base = wall_s();
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(base + s);

    assert_eq!(
        *role.neg.borrow(),
        governor::Neg::Hold,
        "before the first tick"
    );
    role.tick(at(0)).await;
    assert_eq!(row_at().await, Some((at(0), Live::Closed)));
    assert_eq!(*role.neg.borrow(), governor::Neg::MayStart);
    role.live(*relay, Status::Interrupted).await;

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
    role.tick(at(10)).await;
    assert_eq!(*role.neg.borrow(), governor::Neg::Hold, "no read of wanted");
    role.tick(at(20)).await;
    db.allow_connections(true).await;
    assert_eq!(
        row_at().await,
        Some((at(0), Live::Closed)),
        "no row while PostgreSQL takes no connection"
    );
    reached("the lock taken again", || async {
        shared_holders(&db).await.len() == 1
    })
    .await;
    role.tick(at(30)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(row_at().await, Some((at(30), Live::Closed)));
    assert_eq!(*role.neg.borrow(), governor::Neg::MayStart);
    role.stop().await;
}

/// The ClickHouse files of a release one file ahead of this binary: a new table `pause_probe`.
fn ahead() -> Vec<Migration> {
    let next = Migration {
        version: CLICKHOUSE.last().map_or(0, |m| m.version) + 1,
        name: "pause_probe",
        sql: "-- online\nCREATE TABLE IF NOT EXISTS pause_probe (x UInt64 CODEC(LZ4)) ENGINE = MergeTree ORDER BY x",
    };
    CLICKHOUSE.iter().copied().chain([next]).collect()
}

/// The options of a `migrate` of `ahead` with its 300 s wait on `clock`: it writes the announcement, then waits for the
/// schema lock in exclusive mode (docs/spec/deploy.md#upgrade). The clock tells the fact that it waits: the deadline it
/// asks for.
fn ahead_options<'a>(clickhouse: &'a [Migration], clock: &'a Manual) -> Options<'a> {
    Options {
        files: Files {
            clickhouse,
            postgres: POSTGRES,
        },
        clock,
        ..Options::new()
    }
}

/// Waits until the `migrate` of `clock` has written its announcement and waits for the lock.
async fn announced(clock: &Manual) {
    tokio::time::timeout(DEADLINE, clock.deadline().wait_for(Option::is_some))
        .await
        .expect("migrate wrote no announcement in time")
        .unwrap();
}

/// The condition that the row `l` of `pg_locks` is the schema lock of this database, whose key `SCHEMA_KEY` is `$1`, in
/// shared mode, held or asked for (docs/spec/deploy.md#upgrade). The mode alone does not tell it: a collect that waits
/// holds `prune_waits` in that mode too (docs/spec/flow.md#late-role).
const SCHEMA_SHARED: &str = "l.locktype = 'advisory' AND l.mode = 'ShareLock' AND l.objsubid = 1 \
     AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
     AND ((l.classid::bigint << 32) | l.objid::bigint) = $1";

/// The sessions of the roles that hold the schema lock in shared mode, by pid with their application name. An epoch
/// transaction holds it too, for its `batch` row (trigger batch_fence), on the writer's connection, which has no name:
/// it is no hold of a role.
async fn shared_holders(db: &TempDb) -> Vec<(i32, String)> {
    db.postgres()
        .query(
            &format!(
                "SELECT l.pid, a.application_name FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
                 WHERE {SCHEMA_SHARED} AND l.granted AND a.application_name <> '' ORDER BY l.pid"
            ),
            &[&SCHEMA_KEY],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

async fn terminate(db: &TempDb, pid: i32) {
    db.postgres()
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap();
    reached("the backend ended", || async {
        !shared_holders(db).await.iter().any(|(p, _)| *p == pid)
    })
    .await;
}

/// Waits until the role holds the lock again on a new connection, after the end of its backend `before`.
async fn taken_again(db: &TempDb, before: i32) {
    reached("the lock taken again", || async {
        let now = shared_holders(db).await;
        now.len() == 1 && now[0].0 != before && now[0].1 == "bigbrotr collect"
    })
    .await;
}

// Property: the flow holds the schema lock in shared mode on a connection that `pg_stat_activity` names
// `bigbrotr collect`, reads the announcement at each governor tick, and asks the role to pause at the first tick that
// finds a live one; it keeps the lock, and `migrate` applies only once the role released it after its last epoch.
// Hostile: a row that a killed `migrate` left (written by SQL, no `migrate` holds its lock) pauses nothing, nor does an
// announcement that comes and goes between two ticks (a `migrate` that gives up). Restricted: the governor's store is
// the ClickHouse user `collect`; PostgreSQL has its one role (docs/spec/code.md#isolation).
// Sources of truth: pg_locks and pg_stat_activity; the `migrate` of the store with one file more than this binary,
// which writes the row and waits for the lock in exclusive mode (docs/spec/deploy.md#upgrade); the ticks of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn announcement_read_at_the_tick() {
    let db = TempDb::new().await;
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    let base = wall_s();
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(base + s);
    role.tick(at(0)).await;
    let holders = shared_holders(&db).await;
    assert_eq!(holders.len(), 1, "{holders:?}");
    assert_eq!(holders[0].1, "bigbrotr collect");
    db.postgres()
        .execute(
            "INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_left_by_a_kill', now())",
            &[],
        )
        .await
        .unwrap();
    role.tick(at(10)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));
    // An announcement that comes and goes between two ticks: `migrate` gives up, and the role never saw it.
    {
        let (files, clock) = (ahead(), Manual::new(0));
        let o = ahead_options(&files, &clock);
        let mut run = std::pin::pin!(store_migrations::run(db.store(), &o));
        tokio::select! {
            r = &mut run => panic!("migrate ended with the lock held: {r:?}"),
            () = announced(&clock) => {}
        }
        clock.set(300_000);
        let e = tokio::time::timeout(DEADLINE, run)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(e.exit_code(), 1, "{e}");
    }
    role.tick(at(15)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(shared_holders(&db).await, holders);
    let (files, clock) = (ahead(), Manual::new(0));
    let o = ahead_options(&files, &clock);
    let mut run = std::pin::pin!(store_migrations::run(db.store(), &o));
    tokio::select! {
        r = &mut run => panic!("migrate ended with the lock held: {r:?}"),
        () = announced(&clock) => {}
    }
    assert_eq!(
        role.asked.try_recv(),
        Err(TryRecvError::Empty),
        "before the tick"
    );
    role.tick(at(20)).await;
    assert_eq!(role.asked.try_recv(), Ok(Asked::Pause(Pause::Migration)));
    role.tick(at(30)).await;
    assert_eq!(
        shared_holders(&db).await,
        holders,
        "the lock stays until the stop"
    );
    role.stop().await;
    let doc = tokio::time::timeout(DEADLINE, run).await.unwrap().unwrap();
    assert_eq!(doc.applied.len(), 1);
    assert_eq!(doc.applied[0].name, "pause_probe");
    assert!(shared_holders(&db).await.is_empty());
    let left: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM migration_announce", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
}

// Property: the tick reads `prune_pause` and asks the role to pause for a prune at the first tick that finds it held by
// a session of this database; the schema lock stays until the role stops. Hostile: the same lock held by a session of
// another database (another test on the shared server) pauses nothing, nor does a hold that comes and goes between two
// ticks. Restricted: the reader is the role's store, the ClickHouse user `collect` and the one PostgreSQL role:
// `pg_locks` needs no grant. Sources of truth: the key `hashtext('prune_pause')` of docs/spec/data.md#postgresql, taken
// by SQL of this test; pg_locks; the ticks of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prune_pause_read_at_the_tick() {
    let (db, other) = (TempDb::new().await, TempDb::new().await);
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    let base = wall_s();
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(base + s);
    let (take, free) = (
        "SELECT pg_advisory_lock(hashtext('prune_pause'))",
        "SELECT pg_advisory_unlock(hashtext('prune_pause'))",
    );
    role.tick(at(0)).await;
    let holders = shared_holders(&db).await;
    other.postgres().execute(take, &[]).await.unwrap();
    role.tick(at(10)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));
    db.postgres().execute(take, &[]).await.unwrap();
    db.postgres().execute(free, &[]).await.unwrap();
    role.tick(at(20)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));
    db.postgres().execute(take, &[]).await.unwrap();
    role.tick(at(30)).await;
    assert_eq!(role.asked.try_recv(), Ok(Asked::Pause(Pause::Prune)));
    assert_eq!(
        shared_holders(&db).await,
        holders,
        "the lock stays until the stop"
    );
    role.stop().await;
    assert!(shared_holders(&db).await.is_empty());
}

/// The key of the schema lock as #624 names it, 0x6262736368656d61 ("bbschema").
const SCHEMA_KEY: i64 = 0x6262_7363_6865_6d61;

/// Takes the schema lock in exclusive mode on the session of the test, as a `migrate` that applies, at the end of the
/// backend of the role that holds it. The session asks for the lock first, and the session of `other`, a database that
/// the test has for this, ends the backend while it waits: so PostgreSQL gives it the lock before any take of the role
/// that sees the end.
async fn exclusive_after_end(db: &TempDb, other: &TempDb) {
    let pid: i32 = db
        .postgres()
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    let (held, ()) = tokio::join!(
        db.postgres()
            .execute("SELECT pg_advisory_lock($1)", &[&SCHEMA_KEY]),
        reached("the test waits for the lock of the role", || async {
            let ended = other
                .postgres()
                .query(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                     WHERE application_name = 'bigbrotr collect' AND pid = ANY (pg_blocking_pids($1))",
                    &[&pid],
                )
                .await
                .unwrap();
            !ended.is_empty()
        })
    );
    held.unwrap();
}

/// The highest epoch of the `batch` rows of collect.
async fn last_batch(db: &TempDb) -> Option<i64> {
    db.postgres()
        .query_one(
            "SELECT max(epoch) FROM batch WHERE writer IN ('live', 'bulk')",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// Makes the open epoch of the chain due on `clock`, once the chain waits for its end: the chain seals it and sends
/// it. Returns its seal time.
async fn due(clock: &Manual) -> i64 {
    let now = clock.now();
    let at = *tokio::time::timeout(
        DEADLINE,
        clock.deadline().wait_for(|d| d.is_some_and(|d| d > now)),
    )
    .await
    .expect("the chain waits for no epoch end")
    .unwrap();
    let at = at.unwrap();
    clock.set(at);
    at
}

// Property: collect sees the end of the connection of its schema lock at once, not at the next governor tick
// (#1898). The backend of the lock ended by `pg_terminate_backend` (hostile) and a session that takes the lock in
// exclusive mode at once, as a `migrate` that applies, so no hold comes within `RETAKE` (restricted): the role asks to
// end with no tick sent, and no `batch` row of collect is written after the exclusive hold is taken, although the
// chain sealed an epoch after it and sends it: the epoch transaction is refused while the hold lasts
// (trigger batch_fence), and the epoch stays in flight until the role ends the chain. Race: the connection ends during
// a governor tick, five times: each end is taken again once, on a new connection, with no ask. Sources of truth:
// pg_locks and pg_stat_activity; the `batch` rows by SQL on the session that holds the lock; the ticks of the test and
// its chain clock, which seals the epoch after the hold; the key of the schema lock as #624 names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_schema_lock_seen_at_once() {
    let (db, other) = (TempDb::new().await, TempDb::postgres_only().await);
    let clock = Manual::new(now_ms());
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: live_on(&clock),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: None,
    };
    let mut role = Role::start_with(&db, Counter::from(0), calm(), wiring).await;
    let base = wall_s();
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(base + s);
    role.tick(at(0)).await;

    // The race: each end during a tick is taken again once.
    for n in 1..=5 {
        let before = shared_holders(&db).await;
        assert_eq!(before.len(), 1, "{before:?}");
        tokio::join!(terminate(&db, before[0].0), role.tick(at(10 * n)));
        taken_again(&db, before[0].0).await;
        role.tick(at(10 * n + 5)).await;
        assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty), "end {n}");
    }

    // One epoch acknowledged before the hold.
    due(&clock).await;
    let first = tokio::time::timeout(DEADLINE, role.acks.live.wait_for(Option::is_some))
        .await
        .expect("no epoch acknowledged")
        .unwrap()
        .unwrap()
        .epoch;
    exclusive_after_end(&db, &other).await;
    let held = last_batch(&db).await;
    assert!(held >= Some(i64::try_from(first).unwrap()), "{held:?}");
    let sealed = due(&clock).await;
    reached("the epoch sealed after the hold is in flight", || async {
        *role.running.live.borrow() == Some(at_ms(sealed))
    })
    .await;
    let asked = tokio::select! {
        asked = tokio::time::timeout(DEADLINE, &mut role.asked) => asked.expect("no ask in time").unwrap(),
        _ = role.acks.live.wait_for(|a| a.is_some_and(|a| Some(i64::try_from(a.epoch).unwrap()) > held)) => {
            panic!("an epoch acknowledged after the exclusive hold")
        }
    };
    assert_eq!(
        asked,
        Asked::Lost(
            "no hold within 2 s: another session holds the schema lock in exclusive mode (a migrate applies), or \
             PostgreSQL does not answer".into()
        )
    );
    assert_eq!(
        *role.running.live.borrow(),
        Some(at_ms(sealed)),
        "the epoch waits"
    );
    // As the role: the chain ends with no last epoch.
    role.chain.abort();
    let _ = (&mut role.chain).await;
    assert_eq!(last_batch(&db).await, held, "a batch row after the hold");
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();
}

// Property: a schema lock lost with its connection is taken again at once on a new connection, with no ask. When the
// hold cannot be proven again, the role is asked to end with no clean stop, never to pause: (1) a `migrate` applied
// while no hold was there (the schema is newer than the binary): it took the lock in exclusive mode before the take of
// the role, which waits behind it, and wrote its ledger row; (2) a session holds the lock in exclusive mode, as
// `migrate` does while it applies, so no hold comes within `RETAKE`. (3) A `migrate` that waits with its live
// announcement: the new hold is kept through the announcement and the role is asked to pause, which it makes with that
// hold; `migrate` applies only after the role released it. Hostile: the backend of the lock ended by
// `pg_terminate_backend`. Race: the apply, the hold and the announcement in the gap between two ticks. Sources of
// truth: pg_locks and pg_stat_activity; the ledger row of a later migration and the `migrate` of the store; the key of
// the schema lock as #624 names it, 0x6262736368656d61 ("bbschema").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_schema_lock_taken_again() {
    let (db, other) = (TempDb::new().await, TempDb::postgres_only().await);
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    let base = wall_s();
    let at = |s: u64| UNIX_EPOCH + Duration::from_secs(base + s);
    role.tick(at(0)).await;
    let first = shared_holders(&db).await;
    terminate(&db, first[0].0).await;
    taken_again(&db, first[0].0).await;
    role.tick(at(10)).await;
    assert_eq!(role.asked.try_recv(), Err(TryRecvError::Empty));

    // (1) The apply in the gap: the role waits to take the lock again behind the exclusive hold of the test, which
    // writes the ledger row of a later migration as a `migrate` of a newer binary leaves it, then lets go. A whole
    // `migrate` would hold the lock past `RETAKE` on a busy engine: the take then ends the role as in (2).
    exclusive_after_end(&db, &other).await;
    let later = i32::try_from(POSTGRES.last().map_or(0, |m| m.version) + 1).unwrap();
    db.postgres()
        .execute(
            "INSERT INTO schema_migrations (version, name, sha256, applied) VALUES ($1, 'later', repeat('0', 64), now())",
            &[&later],
        )
        .await
        .unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();
    let asked = tokio::time::timeout(DEADLINE, &mut role.asked).await;
    match asked.expect("no ask in time") {
        Ok(Asked::Lost(why)) => assert!(
            why.starts_with("the schema changed, or cannot be read, while the lock was lost: ")
                && why.contains(&format!("{later:04}")),
            "{why}"
        ),
        asked => panic!("{asked:?}"),
    }
    reached("the new hold went", || async {
        shared_holders(&db).await.is_empty()
    })
    .await;
    role.stop().await;

    // (2) The exclusive hold in the gap.
    let db = TempDb::new().await;
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    role.tick(at(0)).await;
    exclusive_after_end(&db, &other).await;
    let asked = tokio::time::timeout(DEADLINE, &mut role.asked).await;
    assert_eq!(
        asked.expect("no ask in time"),
        Ok(Asked::Lost(
            "no hold within 2 s: another session holds the schema lock in exclusive mode (a migrate applies), or \
             PostgreSQL does not answer".into()
        ))
    );
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&SCHEMA_KEY])
        .await
        .unwrap();
    role.stop().await;

    // (3) The announcement in the gap, of a `migrate` that a role of the test keeps waiting.
    let db = TempDb::new().await;
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    role.tick(at(0)).await;
    let first = shared_holders(&db).await;
    let census = SchemaLock::shared(db.store(), "census")
        .await
        .unwrap()
        .unwrap();
    let (files, clock) = (ahead(), Manual::new(0));
    let o = ahead_options(&files, &clock);
    let mut run = std::pin::pin!(store_migrations::run(db.store(), &o));
    tokio::select! {
        r = &mut run => panic!("migrate ended with the lock held: {r:?}"),
        () = announced(&clock) => {}
    }
    terminate(&db, first[0].0).await;
    let asked = tokio::time::timeout(DEADLINE, &mut role.asked).await;
    assert_eq!(
        asked.expect("no ask in time"),
        Ok(Asked::Pause(Pause::Migration))
    );
    let names: Vec<String> = shared_holders(&db)
        .await
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names.contains(&"bigbrotr collect".to_owned()), "{names:?}");
    role.stop().await;
    census.release().await.unwrap();
    let doc = tokio::time::timeout(DEADLINE, run).await.unwrap().unwrap();
    assert_eq!(doc.applied.len(), 1, "migrate applied after the release");
}

/// How many sessions hold the schema lock in shared mode or ask for it.
async fn shared_requests(db: &TempDb) -> u64 {
    let n: i64 = db
        .postgres()
        .query_one(
            &format!("SELECT count(*) FROM pg_locks l WHERE {SCHEMA_SHARED}"),
            &[&SCHEMA_KEY],
        )
        .await
        .unwrap()
        .get(0);
    u64::try_from(n).unwrap()
}

// Property: a paused role waits for the announcement to go with no schema lock, held or asked for: it takes the lock
// again only once the row is gone (docs/spec/collect.md#start-stop-crash, "An upgrade"), so `migrate` never finds it
// among the holders (docs/spec/deploy.md#upgrade, step 4). A session holds the schema lock in exclusive mode, as
// `migrate` does while it applies, and a `migrate` waits with its live announcement: each tick reads the row and the
// next tick goes in; a role that asked for the lock at a tick would wait behind the exclusive hold, so the third tick
// would never go in. Once that `migrate` gives up and deletes the row, the next tick ends the wait, and the sign of life
// that it returns, a session of the role, is open while the locks are read. Hostile: a row that a killed `migrate` left
// (written by SQL) ends the wait at the first tick. Race: the ticks come while `migrate` waits. Restricted: the stores
// of the wait are the ClickHouse user `collect`. Sources of truth: pg_locks; the `migrate` of the store with one file
// more than this binary; the key of the schema lock as #624 names it, 0x6262736368656d61 ("bbschema").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paused_role_waits_without_the_lock() {
    let db = TempDb::new().await;
    let stores = || async { Ok(db.store_as("collect").await) };
    let at = |n: u64| UNIX_EPOCH + Duration::from_secs(wall_s() + n);
    db.postgres()
        .execute(
            "INSERT INTO migration_announce (id, version, at) VALUES (1, '9999_left_by_a_kill', now())",
            &[],
        )
        .await
        .unwrap();
    let (ticks, rx) = mpsc::channel(1);
    ticks.send(at(0)).await.unwrap();
    let engines = LastLook::default();
    tokio::time::timeout(DEADLINE, super::super::gone(stores, rx, None, &engines))
        .await
        .expect("a row left by a killed migrate ends the wait at the first tick");

    // The hold is on the connection of the test's store, so `migrate` runs on a store of its own: an advisory lock
    // is taken again by the session that holds it.
    let key = 0x6262_7363_6865_6d61_i64;
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&key])
        .await
        .unwrap();
    let admin: String = db
        .clickhouse()
        .query("SELECT currentUser()")
        .fetch_one()
        .await
        .unwrap();
    let migrator = db.store_as(&admin).await;
    let (files, clock) = (ahead(), Manual::new(0));
    let o = ahead_options(&files, &clock);
    let mut run = std::pin::pin!(store_migrations::run(&migrator, &o));
    tokio::select! {
        r = &mut run => panic!("migrate ended with the lock held: {r:?}"),
        () = announced(&clock) => {}
    }
    let (ticks, rx) = mpsc::channel(1);
    let engines = LastLook::default();
    let mut wait = std::pin::pin!(super::super::gone(stores, rx, None, &engines));
    // One tick waits in the channel: the third goes in only once the read of the first has ended.
    for n in 0..3 {
        tokio::time::timeout(DEADLINE, async {
            tokio::select! {
                _ = &mut wait => panic!("the wait ended while the announcement is live"),
                sent = ticks.send(at(n)) => sent.unwrap(),
            }
        })
        .await
        .expect("a tick of the wait asked for the schema lock and waits behind the exclusive hold");
    }
    assert_eq!(engines.answer(), Ok(()), "a paused role is ready");
    assert_eq!(shared_requests(&db).await, 0);

    clock.set(300_000);
    let e = tokio::time::timeout(DEADLINE, run)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let sign = tokio::time::timeout(DEADLINE, async {
        let mut n = 3;
        loop {
            tokio::select! {
                sign = &mut wait => return sign,
                sent = ticks.send(at(n)) => sent.unwrap(),
            }
            n += 1;
        }
    })
    .await
    .expect("the wait ends at a tick after the announcement is gone");
    let _sign = sign.expect("the wait ends with a sign of life");
    assert_eq!(shared_requests(&db).await, 0);
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&key])
        .await
        .unwrap();
}

// Property: at each tick every relay's `relay_status` row holds the snapshot of its actor and collect's own values
// (the cold bytes that the writer publishes, the `wanted` rows that the runner counted, no seen-on-no-other share under
// the floor of the sample), and the probe fields that the runner wrote keep
// their values; a quiet tick changes no row (`at` stays); after PostgreSQL ends collect's connections, the next tick
// writes the rows and the `governor` row again; at the stop each row holds the last snapshot of its actor. Source of
// truth: `Handle::status` before and after the tick (equal, so the tick read exactly them), mapped by hand from
// docs/spec/data.md#postgresql; docs/spec/flow.md#status (upserted at the 10 s tick for the relays whose values
// changed); docs/spec/flow.md#seen-on-no-other (NULL under 1,000 sampled ids). Hostile: PostgreSQL ends every
// connection of collect. Race: a probe written between two ticks.
#[tokio::test]
async fn status_rows_tick() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(3),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 2).await;
    // Only the months of now are hot: the history rows of the corpus wait as cold rows of their relay.
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Recent).await;
    for (relay, url) in &relays {
        role.spawn(*relay, url);
        role.live(*relay, Status::Open).await;
    }
    let first = relays[0].0;
    // One event here and at each step below: once the actor read it, no later one changes the snapshot.
    net.publish(0, synthetic_at(1, wall_s()).remove(0));
    reached("the live event reaches the actor", || async {
        role.status(first).live_event_at_ms.is_some()
    })
    .await;
    // A history page of the corpus gives the first relay cold rows; the runner counted 7 `wanted` rows of it.
    role.pool.credit().set(1 << 20);
    read_actors(&role.actors)[&first].history(
        bigbrotr_core::Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 100,
        },
        bigbrotr_core::Class::Paged,
        SessionId(5_000),
        None,
    );
    reached("the cold rows of the first relay", || async {
        role.cold
            .bulk
            .borrow()
            .relays
            .get(&first)
            .is_some_and(|&b| b > 0)
    })
    .await;
    role.board.wanted(first, 7);

    // Two ticks between two equal snapshots: the first wrote exactly them, the second had nothing to write. The live
    // rate of an actor changes with no event, at the end of its span of 10 s, so the pair is tried again until no
    // change falls into it.
    let mut s = wall_s();
    let (at, quiet, cold, rows) = loop {
        let before = (role.snapshots(), role.cold.bulk.borrow().clone());
        let at = UNIX_EPOCH + Duration::from_secs(s + 10);
        s += 20;
        role.tick(at).await;
        let rows = status_rows(&db).await;
        role.tick(UNIX_EPOCH + Duration::from_secs(s)).await;
        if (role.snapshots(), role.cold.bulk.borrow().clone()) == before {
            break (at, before.0, before.1, rows);
        }
        assert!(
            s < wall_s() + 200,
            "the snapshots never stayed equal over two ticks"
        );
    };
    // A row whose values did not change at the last tick keeps the time of the tick that wrote them.
    let mut written = BTreeMap::new();
    for (relay, snapshot) in &quiet {
        let row = row_of(&rows, *relay);
        assert!(row.at <= at, "relay {relay:?}");
        written.insert(*relay, row.at);
        assert_eq!(
            from_row(&row.tick),
            from_snapshot(snapshot),
            "relay {relay:?}"
        );
        let (cold, wanted) = if *relay == first {
            (cold.relays[&first], Some(7))
        } else {
            (0, None)
        };
        assert_eq!(
            (
                row.tick.cold_bytes,
                row.tick.wanted,
                row.tick.seen_on_no_other,
                row.tick.class
            ),
            (Some(i64::try_from(cold).unwrap()), wanted, None, None),
            "relay {relay:?}"
        );
    }

    // A quiet tick writes no row.
    let rows = status_rows(&db).await;
    for (relay, _) in &relays {
        assert_eq!(row_of(&rows, *relay).at, written[relay]);
    }

    // The runner writes a probe under the lock of the rows; the next tick keeps it.
    let probe = Probe {
        history_filter: None,
        class: Some(bigbrotr_core::Class::Paged),
        probed_at: Some(at),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
    };
    {
        let _rows = role.board.write().await;
        db.store().write_probe(first, at, &probe).await.unwrap();
    }
    let seen = role.status(first).live_event_at_ms;
    net.publish(0, synthetic_at(1, wall_s() + 1).remove(0));
    reached("a new live event", || async {
        role.status(first).live_event_at_ms != seen
    })
    .await;
    let later = UNIX_EPOCH + Duration::from_secs(s + 10);
    role.tick(later).await;
    let row = row_of(&status_rows(&db).await, first);
    assert_eq!(row.at, later);
    assert_eq!(
        (row.tick.class, row.tick.auth_required),
        (Some(relay_status::Class::Paged), Some(false)),
        "the tick wrote back a probe field"
    );

    // PostgreSQL ends every connection of collect; a new live event changes the row of the first relay.
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap();
    let seen = role.status(first).live_event_at_ms;
    net.publish(0, synthetic_at(1, wall_s() + 2).remove(0));
    reached("a new live event", || async {
        role.status(first).live_event_at_ms != seen
    })
    .await;
    let back = UNIX_EPOCH + Duration::from_secs(s + 20);
    role.tick(back).await;
    let governor = rows::governor::read(db.postgres()).await.unwrap().unwrap();
    assert_eq!(governor.at, back, "the governor row did not come back");
    let row = row_of(&status_rows(&db).await, first);
    assert_eq!(row.at, back, "the relay status row did not come back");
    assert_eq!(
        row.tick.live_event_at,
        role.status(first).live_event_at_ms.map(at_ms)
    );

    // The stop: each row holds the last snapshot of its actor.
    let last = role.stop().await;
    let rows = status_rows(&db).await;
    for (relay, snapshot) in &last {
        assert_eq!(
            from_row(&row_of(&rows, *relay).tick),
            from_snapshot(snapshot),
            "relay {relay:?}"
        );
    }
}

// Property: the row of a relay whose actor the runner stopped gets the last snapshot of that actor, also when the
// write of the tick after the stop fails: the next tick that writes takes it. Source of truth: `Handle::join` of the
// stopped actor, mapped by hand from docs/spec/data.md#postgresql (`relay_status`); docs/spec/flow.md#status (the
// rows at the 10 s tick). Hostile: PostgreSQL refuses the write of the rows after their read.
#[tokio::test]
async fn status_row_of_a_removed_relay() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(3),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 1).await;
    let (relay, url) = &relays[0];
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    role.spawn(*relay, url);
    role.live(*relay, Status::Open).await;
    let s = wall_s();
    role.tick(UNIX_EPOCH + Duration::from_secs(s)).await;
    let running = row_of(&status_rows(&db).await, *relay);
    assert_eq!(running.tick.socket, relay_status::Socket::Connected);
    // A live event after the tick: the last snapshot differs from the row.
    for e in synthetic_at(1, wall_s()) {
        net.publish(0, e);
    }
    reached("a live event", || async {
        role.status(*relay).live_event_at_ms.is_some()
    })
    .await;

    // The runner removes the relay (`Runner::stop_relay`).
    let handle = role.actors.write().unwrap().remove(relay).unwrap();
    handle.stop(Stop::Removed);
    let last = handle.join().await;
    assert_ne!(from_snapshot(&last), from_row(&running.tick));
    role.board.ended(*relay, last.clone());

    // PostgreSQL refuses each write of the rows; their read still passes.
    db.postgres()
        .batch_execute(
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$; \
             CREATE TRIGGER refuse BEFORE INSERT OR UPDATE ON relay_status \
             FOR EACH ROW EXECUTE FUNCTION refuse();",
        )
        .await
        .unwrap();
    role.tick(UNIX_EPOCH + Duration::from_secs(s + 10)).await;
    assert_eq!(
        row_of(&status_rows(&db).await, *relay).at,
        running.at,
        "a write passed the trigger"
    );
    db.postgres()
        .batch_execute("DROP TRIGGER refuse ON relay_status")
        .await
        .unwrap();
    let back = UNIX_EPOCH + Duration::from_secs(s + 20);
    role.tick(back).await;
    let row = row_of(&status_rows(&db).await, *relay);
    assert_eq!(row.at, back, "the last snapshot was not written");
    assert_eq!(from_row(&row.tick), from_snapshot(&last));
    role.stop().await;
}

/// The `pinned` of the cursor of `relay`, by SQL; `None` also with no cursor row.
async fn live_pinned(db: &TempDb, relay: RelayId) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT pinned FROM cursor WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

// Property: the `relay_status` row of a relay that holds cold rows of live and had copies rejected holds the `pinned`
// of its live cursor, which cold rows of history do not set, and the counts of the day by reject reason, as the session
// ends gave them; a relay with neither holds NULL in both. A collect started again on the same day keeps those counts
// in the row, also when PostgreSQL refuses its first write: the counts of the earlier process are taken once. Source of
// truth: the cursor by SQL; docs/spec/data.md#postgresql (`pinned`, `invalid`: counts by reject reason today);
// docs/spec/collect.md#verification (the reject reasons, `too_large:<kind>`; `skipped` and `out_of_filter` are no
// reject) applied by hand to the `rejected` map of the session end that the tap took before the stage; the mode text of
// `Hostile::Malformed` (one message per reject reason) for the reasons by hand. Hostile: a relay answers each history
// `REQ` with every reject reason first. Restricted: PostgreSQL refuses the first write of the rows after the restart.
// Race: the counts of the day come before the first write of the restarted collect.
#[tokio::test]
async fn status_rows_pinned_and_invalid() {
    let db = TempDb::new().await;
    // One event in each of 6 months: an epoch of history takes the rows of 4 before they are due, so those of 2 wait on
    // after it (docs/spec/flow.md#epoch, "Hot and cold months").
    let month = |m: u64| SYNTHETIC_BASE + m * 31 * 86_400;
    let corpus: Vec<_> = (0..6).flat_map(|m| synthetic_at(1, month(m))).collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 2).await;
    let (quiet, bad) = (relays[0].0, relays[1].0);
    let clock = Manual::new(now_ms());
    let wiring = || Wiring {
        hot: Hot::Recent,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: history_on(&clock),
        stage: Arc::new(store_chain::Wall),
        checks: true,
        table: None,
    };
    // Each tick is the `k`-th 10 s of the UTC day of `ms`: the ticks after the session end are of its day and come
    // after those of the climb, and a day that changed in the run only moves them later.
    let tick_at = |ms: i64, k: i64| at_ms(ms.div_euclid(DAY_MS) * DAY_MS + k * 10_000);
    let mut role = Role::start_with(&db, Counter::from(0), calm(), wiring()).await;
    for (relay, url) in &relays {
        role.spawn(*relay, url);
        role.live(*relay, Status::Open).await;
    }
    // Calm ticks raise the governor's credit by 1/20 of the cap each, rounded down, up to the cap: 21 calm ticks reach
    // it. The parts, the merge pool and the delayed inserts are read on the whole server, and the chain time follows the
    // load of the host, so a tick beside another test can keep the credit (the dead band) or halve it
    // (docs/spec/flow.md#governor; 20 raises give 1048560, #1927): the ticks go on until the credit is at the cap.
    let start_ms = now_ms();
    let first = tokio::time::Instant::now();
    let mut climb = 0;
    while role.pool.credit().get() < calm().max {
        assert!(
            first.elapsed() < DEADLINE,
            "the credit is not at the cap after {climb} ticks"
        );
        climb += 1;
        role.tick(tick_at(start_ms, climb)).await;
    }
    assert_eq!(role.pool.credit().get(), calm().max);
    let history = |role: &Role, relay: RelayId, session: u64| {
        read_actors(&role.actors)[&relay].history(
            bigbrotr_core::Window {
                t_from: month(0),
                t_to: month(6),
            },
            bigbrotr_core::Class::Paged,
            SessionId(session),
            None,
        );
    };
    history(&role, quiet, 4_000);
    until(
        &mut role.saw,
        "the history session of the quiet relay",
        |s| s.relay == quiet && s.method == Method::Req && s.status == Status::Ok,
        |_| false,
    )
    .await;
    // From now on relay 1 answers each `REQ` with the bad messages first: its live `REQ` went out before.
    net.set_hostile(1, Some(Hostile::Malformed)).unwrap();
    history(&role, bad, 5_000);
    let ended = until(
        &mut role.saw,
        "the history session of the hostile relay",
        |s| s.relay == bad && s.method == Method::Req && s.status != Status::Open,
        |_| false,
    )
    .await;
    net.set_hostile(1, None).unwrap();
    let want: serde_json::Map<String, serde_json::Value> = ended
        .rejected
        .iter()
        .filter(|(k, _)| !["skipped", "out_of_filter"].contains(&k.as_str()))
        .map(|(k, n)| (k.clone(), serde_json::Value::from(*n)))
        .collect();
    let reasons: BTreeSet<&str> = want
        .keys()
        .map(|k| k.split_once(':').map_or(k.as_str(), |(r, _)| r))
        .collect();
    assert_eq!(
        reasons,
        BTreeSet::from([
            "bad_json",
            "duplicate_key",
            "missing_field",
            "bad_field",
            "too_large",
            "bad_id",
            "bad_sig"
        ]),
        "{ended:?}"
    );
    // `too_large` by the kind of the stored event that the message was made from.
    let kinds: BTreeSet<String> = corpus
        .iter()
        .map(|e| format!("too_large:{}", e.kind.0))
        .collect();
    assert!(want.keys().any(|k| kinds.contains(k)), "{want:?}");
    let want = Some(serde_json::Value::Object(want));
    let ended_ms = ended.ended_ms.unwrap();
    let day = |k: i64| tick_at(ended_ms, climb + k);
    // The cold rows of history set no `pinned`, in the cursor or in the row, also when they wait on after an epoch of
    // that lane, whose writer then says since when. A row gives its history permit back as it goes into its cold buffer.
    reached("every row of history is cold", || async {
        role.pool.in_use(PoolKind::History) == 0
    })
    .await;
    clock.set(clock.now() + i64::try_from(Lane::Bulk.epoch().as_millis()).unwrap());
    reached("an epoch of history that leaves cold rows", || async {
        let waits = role.cold.bulk.borrow().pinned.clone();
        waits.contains_key(&bad) && waits.contains_key(&quiet)
    })
    .await;
    assert_eq!(live_pinned(&db, bad).await, None);
    net.publish(1, synthetic_at(1, SYNTHETIC_BASE + 200).remove(0));
    reached("the live cursor of the hostile relay pinned", || async {
        live_pinned(&db, bad).await.is_some()
    })
    .await;
    reached("the stage counted the rejects", || async {
        role.board.invalid_on(day(1)).contains_key(&bad)
    })
    .await;
    role.tick(day(1)).await;
    let rows = status_rows(&db).await;
    let row = row_of(&rows, bad);
    assert!(live_pinned(&db, bad).await.is_some());
    assert_eq!(
        (row.tick.pinned, &row.tick.invalid),
        (live_pinned(&db, bad).await, &want)
    );
    let row = row_of(&rows, quiet);
    assert_eq!((row.tick.pinned, row.tick.invalid), (None, None));
    assert_eq!(live_pinned(&db, quiet).await, None);

    // Started again on the same day; PostgreSQL refuses the first write of the rows after their read.
    role.stop_at(day(2)).await;
    let mut role = Role::start_with(&db, Counter::from(10_000), calm(), wiring()).await;
    for (relay, url) in &relays {
        role.spawn(*relay, url);
        role.live(*relay, Status::Open).await;
    }
    db.postgres()
        .batch_execute(
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$; \
             CREATE TRIGGER refuse BEFORE INSERT OR UPDATE ON relay_status \
             FOR EACH ROW EXECUTE FUNCTION refuse();",
        )
        .await
        .unwrap();
    role.tick(day(3)).await;
    db.postgres()
        .batch_execute("DROP TRIGGER refuse ON relay_status")
        .await
        .unwrap();
    role.tick(day(4)).await;
    let rows = status_rows(&db).await;
    let row = row_of(&rows, bad);
    assert_eq!(row.at, day(4), "the restarted collect wrote no row");
    assert_eq!(
        (row.tick.pinned, &row.tick.invalid),
        (live_pinned(&db, bad).await, &want)
    );
    let row = row_of(&rows, quiet);
    assert_eq!((row.tick.pinned, row.tick.invalid), (None, None));
    role.stop().await;
}

// Property: a refusal from one relay of a host writes `refused_until` and `refused_wait` into the rows of every relay
// of that host at once, and no relay of the host gets a new connection or request before it; a collect started again
// in the pause takes it from the rows and sends that host nothing; a pause taken while PostgreSQL refuses connections
// is in the rows at the first tick after. Source of truth: docs/spec/collect.md#backoff (rule 1, the pause of the
// host in the rows of all its relays; rule 2; the first pause is the larger of 60 s and the relay's own value);
// the request and upgrade logs of the replay relays; `Table::paused` for the end of the pause. Hostile: the relay
// answers HTTP 429 with `Retry-After: 600`; another one answers its history request with a rate `NOTICE`.
// Restricted: PostgreSQL takes no connection. Race: a second relay of the host starts after the refusal.
#[tokio::test]
async fn host_pause_shared() {
    const RETRY_AFTER_S: u32 = 600;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(30),
        relays: 3,
        rate: Rate::off(),
        hostile: vec![Hostile::Refuse(Refusal::Upgrade {
            status: 429,
            retry_after_s: Some(RETRY_AFTER_S),
            headers: Vec::new(),
        })],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    // Replay relays 3 and 0 are two relays of the host a, 1 is the host b, 2 the host c.
    let at_host = |host: &str, i: usize| {
        canonical(&format!("ws://{host}.replay.test:{}", net.addr(i).port())).unwrap()
    };
    let urls = [
        at_host("a", 3),
        at_host("a", 0),
        at_host("b", 1),
        at_host("c", 2),
    ];
    let mut ids = Vec::new();
    for u in &urls {
        ids.push(db.store().relay_id(u, "operator").await.unwrap());
    }
    let [refusing, beside, other, later] = [ids[0], ids[1], ids[2], ids[3]];

    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    role.spawn(other, &urls[2]);
    role.live(other, Status::Open).await;
    role.spawn(refusing, &urls[0]);
    reached(
        "the pause in the rows of both relays of the host",
        || async {
            let rows = status_rows(&db).await;
            [refusing, beside]
                .iter()
                .all(|r| pause_of(&rows, *r).is_some())
        },
    )
    .await;
    let pause = role
        .shared
        .table
        .paused(&urls[0])
        .expect("the host is paused");
    assert!(pause.wait_s >= RETRY_AFTER_S, "{pause:?}");
    let rows = status_rows(&db).await;
    for relay in [refusing, beside] {
        let row = row_of(&rows, relay);
        assert_eq!(
            (row.refused_until, row.refused_wait),
            (
                Some(at_ms(pause.until_ms)),
                Some(i32::try_from(pause.wait_s).unwrap())
            ),
            "relay {relay:?}"
        );
    }
    assert_eq!(
        pause_of(&rows, other),
        None,
        "the pause reached the row of another host"
    );

    // The other relay of the host starts in the pause: no connection, no request.
    role.spawn(beside, &urls[1]);
    reached(
        "the second relay of the host waits for the pause",
        || async { role.status(beside).socket == net_status::Socket::Refused },
    )
    .await;
    let session = SessionId(1_000);
    read_actors(&role.actors)[&beside].history(
        bigbrotr_core::Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 100,
        },
        bigbrotr_core::Class::Paged,
        session,
        None,
    );
    let ended = until(
        &mut role.saw,
        "the history session of the paused relay",
        |s| s.relay == beside && s.method == Method::Req && s.status != Status::Open,
        |_| false,
    )
    .await;
    assert_eq!(ended.status, Status::Refused);
    let sent = |i: usize| {
        let c = net.counters(i);
        (c.upgrades.len(), c.requests.len())
    };
    assert_eq!(
        sent(0),
        (0, 0),
        "the second relay of the host got something"
    );
    assert_eq!(
        sent(3),
        (1, 0),
        "the refusing relay got more than its refused upgrade"
    );

    // A collect started again in the pause: its table gets the pause from the rows before any actor dials.
    role.stop().await;
    let mut role = Role::start(&db, Counter::from(10_000), calm(), Hot::Every).await;
    role.spawn(other, &urls[2]);
    role.spawn(refusing, &urls[0]);
    role.spawn(beside, &urls[1]);
    role.live(other, Status::Open).await;
    for relay in [refusing, beside] {
        reached("a relay of the host waits for the pause", || async {
            role.status(relay).socket == net_status::Socket::Refused
        })
        .await;
    }
    assert_eq!(role.shared.table.paused(&urls[1]), Some(pause));
    assert_eq!(
        sent(0),
        (0, 0),
        "the restarted collect dialled the paused host"
    );
    assert_eq!(
        sent(3),
        (1, 0),
        "the restarted collect dialled the paused host"
    );

    // PostgreSQL refuses connections and ends collect's: the relay of the host c refuses a history request.
    role.spawn(later, &urls[3]);
    role.live(later, Status::Open).await;
    net.set_hostile(2, Some(Hostile::Refuse(Refusal::Notice(RATE_NOTICE))))
        .unwrap();
    db.allow_connections(false).await;
    db.postgres()
        .execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap();
    // The page goes out on history credit, which no calm tick gave yet.
    role.pool.credit().set(1 << 20);
    read_actors(&role.actors)[&later].history(
        bigbrotr_core::Window {
            t_from: SYNTHETIC_BASE,
            t_to: SYNTHETIC_BASE + 100,
        },
        bigbrotr_core::Class::Paged,
        SessionId(20_000),
        None,
    );
    reached("the refusal pauses the host c", || async {
        role.shared.table.paused(&urls[3]).is_some()
    })
    .await;
    let s = wall_s();
    role.tick(UNIX_EPOCH + Duration::from_secs(s)).await;
    role.tick(UNIX_EPOCH + Duration::from_secs(s + 10)).await;
    assert_eq!(
        pause_of(&status_rows(&db).await, later),
        None,
        "a write passed while PostgreSQL refused connections"
    );
    db.allow_connections(true).await;
    role.tick(UNIX_EPOCH + Duration::from_secs(s + 20)).await;
    let paused = role.shared.table.paused(&urls[3]).unwrap();
    assert_eq!(
        pause_of(&status_rows(&db).await, later),
        Some(at_ms(paused.until_ms)),
        "the pause is not in the row at the first tick after PostgreSQL came back"
    );
    role.stop().await;
}

// Property: the live pool counts the row of each new body of a live relay until the epoch of the row is acknowledged:
// while the epoch waits, more than the contents and at most the received frames; after the acknowledgement, nothing. A
// stage that gives a permit back, or shrinks it, before it sends the copy to the chain leaves the pool under the
// contents (#2164). Source of truth: docs/spec/flow.md#permits (items 1 and 2: the received size when the frame is
// read, then the whole row of a new body until its epoch is confirmed); the events that this test publishes and the
// `REQ` of the relay's log, which gives the subscription id of the frames. The chain clock is a `Manual`: no epoch ends
// before the test moves it.
#[tokio::test]
async fn live_permits_wait_for_their_epoch() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 1).await;
    let clock = Manual::new(now_ms());
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: live_on(&clock),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: None,
    };
    let mut role = Role::start_with(&db, Counter::from(0), calm(), wiring).await;
    let (relay, url) = &relays[0];
    role.spawn(*relay, url);
    role.live(*relay, Status::Open).await;

    let now_s = wall_s();
    let events: Vec<_> = (0..8).map(|k| sized_at(2_000, now_s - k)).collect();
    for e in &events {
        net.publish(0, e.clone());
    }
    while role.tally.copies() < 8 {
        tokio::time::sleep(POLL).await;
    }
    let reqs = net.counters(0).reqs;
    let live = reqs
        .iter()
        .find(|r| r.filters.iter().all(|f| f.limit == Some(0)))
        .unwrap();
    let head = format!(r#"["EVENT","{}",]"#, live.sub).len();
    let sum = |bytes: &dyn Fn(&bigbrotr_core::Event) -> usize| -> u64 {
        u64::try_from(events.iter().map(bytes).sum::<usize>()).unwrap()
    };
    let contents = sum(&|e| e.content.len());
    let frames = sum(&|e| head + e.to_json().len());
    let waiting = role.pool.in_use(PoolKind::Live);
    assert!(role.acks.live.borrow().is_none(), "an epoch ended");
    assert!(
        contents < waiting && waiting <= frames,
        "{waiting} B, of contents of {contents} B in frames of {frames} B"
    );

    // Every epoch is due at once from here on: a copy that the chain took after a seal goes out with the next one. The
    // chain gives the permits of an epoch back just before it tells its acknowledgement.
    while role.pool.in_use(PoolKind::Live) > 0 || role.acks.live.borrow().is_none() {
        let due = *clock.deadline().borrow();
        clock.set(due.map_or(clock.now(), |due| due.max(clock.now())));
        tokio::time::sleep(POLL).await;
    }
    role.stop().await;
}

// Property: a chain that a lock holds shows in the governor by its age alone: with no epoch in flight a tick is calm; a
// tick just before the epoch in flight is an epoch old keeps the credit (the dead band), and the next one has L
// above 0.5 in the `governor` row and the credit halved; after the lock the credit climbs again. It is the chain of
// history, as only its chain gives L. Source of truth:
// docs/spec/flow.md#governor (L: the longer of the median chain time of the last 6 epochs acknowledged and half the age
// of the chain in flight at the tick, / the epoch length; above 0.5 is hot, and a hot tick halves the credit; below
// 0.25 is calm, and a calm tick adds 5% of the cap), the epoch of history of 10 s, the credit counted by hand from 1
// MiB; the lock waiter in `pg_locks`, which says that the epoch in flight is held; the take of that epoch, which is the
// instant of the chain clock that sealed it. Hostile: a second session holds `LOCK TABLE batch` while collect writes.
// The chain clock is a `Manual` that the test moves, so no epoch ends before the lock: the chain time of an epoch is
// how long ClickHouse took to write it, which the load of the host sets, and one that ended after the last calm tick
// made the dead-band tick hot (#1833). Other tests move the server-wide signals of the engine: a tick that saw one is
// not judged (`Role::try_alone`).
#[tokio::test]
async fn governor_sees_a_stalled_chain() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(30),
        relays: 1,
        rate: Rate::live(20.0),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net, 1).await;
    let clock = Manual::new(now_ms());
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: history_on(&clock),
        stage: Arc::new(store_chain::Wall),
        checks: false,
        table: None,
    };
    let mut role = Role::start_with(&db, Counter::from(0), calm(), wiring).await;
    let (relay, url) = &relays[0];
    role.spawn(*relay, url);
    role.live(*relay, Status::Open).await;
    let cap = i64::from(1 << 20);
    let row = async || rows::governor::read(db.postgres()).await.unwrap().unwrap();
    // No epoch in flight and none ended: two calm ticks, 5% of the cap each.
    let start = at_ms(clock.now());
    for n in 1..=2 {
        let (before, after) = role.tick_alone(&db, start).await;
        assert_eq!(after.credit, before + cap / 20, "calm tick {n}: {after:?}");
    }

    // The test's own session takes the lock, then the chain clock seals the first epoch, which waits on the lock. The
    // reads of the test run in the same transaction, each statement on the newest committed rows.
    let lock = db.postgres();
    lock.batch_execute("BEGIN; LOCK TABLE batch IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let due = clock.now() + i64::try_from(Lane::Bulk.epoch().as_millis()).unwrap();
    clock.set(due);
    reached("the chain of history is in flight", || async {
        role.running.bulk.borrow().is_some()
    })
    .await;
    reached("a chain waits on the lock", || async {
        let n: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM pg_locks WHERE relation = 'batch'::regclass AND NOT granted",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        n > 0
    })
    .await;
    let taken = role.running.bulk.borrow().expect("an epoch in flight");
    assert_eq!(taken, at_ms(due));
    // The dead-band tick and the hot tick are judged as a pair, each on a try that saw no other test, from a credit of
    // at least 10% of the cap: its halving is above 1% of the cap, so it is not 0. A try that saw another test may have
    // halved the credit, so the pair starts again; ticks at the take (age 0, L 0) raise the credit first, each calm.
    let first = tokio::time::Instant::now();
    loop {
        assert!(
            first.elapsed() < DEADLINE,
            "every stalled pair saw another test"
        );
        let mut credit = row().await.credit;
        while credit < 2 * (cap / 20) {
            let (before, raised) = role.tick_alone(&db, taken).await;
            assert_eq!(
                raised.credit,
                before + cap / 20,
                "tick at the take: {raised:?}"
            );
            credit = raised.credit;
        }
        // Just before the chain is an epoch old: the dead band, the credit stays.
        let dead_band = taken + Lane::Bulk.epoch() - Duration::from_millis(1);
        let Some((before, dead)) = role.try_alone(&db, dead_band).await else {
            continue;
        };
        assert_eq!(dead.credit, before, "{dead:?}");
        let Some((before, hot)) = role.try_alone(&db, taken + 2 * Lane::Bulk.epoch()).await else {
            continue;
        };
        assert!(hot.l.is_some_and(|l| l > 0.5), "{hot:?}");
        assert_eq!(hot.credit, before / 2, "{hot:?}");
        break;
    }

    // After the lock the epoch commits. Its chain time reaches one of the next two ticks, as the governor loop takes
    // the acknowledgement before or after the first; the chain clock seals no other epoch, so the tick after them has
    // no chain in flight and none ended, and is calm.
    let acked = *role.acks.bulk.borrow();
    lock.batch_execute("ROLLBACK").await.unwrap();
    tokio::time::timeout(
        DEADLINE,
        role.acks
            .bulk
            .wait_for(|a| a.map(|a| a.epoch) != acked.map(|a| a.epoch)),
    )
    .await
    .expect("the epoch was not acknowledged after the lock")
    .unwrap();
    let after = taken + 3 * Lane::Bulk.epoch();
    role.tick(after).await;
    role.tick(after).await;
    let (before, climbed) = role.tick_alone(&db, after).await;
    assert_eq!(climbed.credit, before + cap / 20, "{climbed:?}");
    role.stop().await;
}

// Property: under `bandwidth = "2MB/s"` the history of 20 replay relays beside live reads, from the start, no more
// than 2 MB/s × t up to each instant t; the cap holds it for seconds, and live is not cut. Source of truth: the
// request log of each replay relay on the paused clock, with its answers from the corpus: a history socket has one
// request in flight, so each history request that a later one follows on its relay was read whole by then, at least
// its matching corpus events (each at least the size of the smallest); the rate of the configuration, by hand. Live:
// no live session ends, and no live socket waits unread. Not the bytes that the relays sent: what the kernel buffers
// of a socket hold was not read yet.
#[tokio::test(start_paused = true)]
async fn bandwidth_caps_history() {
    const RELAYS: usize = 20;
    const EVENTS: usize = 2_500;
    let derived = config_with("memory = \"6GB\"\nbandwidth = \"2MB/s\"");
    assert_eq!(derived.bandwidth, Some(2_000_000));
    let rate = derived.bandwidth.unwrap();
    let corpus = synthetic(EVENTS);
    let smallest = corpus.iter().map(|e| e.to_json().len()).min().unwrap();
    // One address per relay, as on the network: the socket caps of an address hold no relay back.
    let mut net = Vec::new();
    for i in 0..RELAYS {
        let config = Config {
            corpus: corpus.clone(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![bigbrotr_replay::Class::Paged],
            served_log: None,
        };
        net.push(
            bigbrotr_replay::Server::spawn_on(relay_ip(i), config)
                .await
                .unwrap(),
        );
    }
    let net = Arc::new(net);
    let net_metrics = NetMetrics::default();
    let map = admit::SharedMap::default();
    let start = tokio::time::Instant::now();
    let shared = super::super::shared(
        Arc::new(ByName),
        Guard::default(),
        Counter::from(0),
        (
            (
                Limits::start(512 << 10),
                Arc::new(KindPolicy::all(Level::Full)),
            ),
            None,
            None,
        ),
        admit::fingerprints(&map),
        (
            derived.bandwidth,
            Duration::ZERO,
            true,
            bigbrotr_net::neg::ListRoom::of_rest(1 << 30),
        ),
        (Arc::new(TokioClock::default()), &net_metrics),
    );
    let pool = Pool::new(64 << 20, 64 << 20, 64 << 20);
    pool.credit().set(64 << 20);
    let (sink, mut reports) = mpsc::channel(512);
    let window = bigbrotr_core::Window {
        t_from: SYNTHETIC_BASE,
        t_to: SYNTHETIC_BASE + u64::try_from(EVENTS).unwrap(),
    };
    let mut actors = Vec::new();
    for i in 0..RELAYS {
        let url = canonical(&format!("ws://r{i}.replay.test:{}", net[i].addr(0).port())).unwrap();
        let relay = RelayId(u32::try_from(i).unwrap() + 1);
        let a = actor::spawn(
            relay,
            url,
            actor::Stored::default(),
            shared.clone(),
            pool.clone(),
            one_sink(sink.clone()),
        );
        a.history(
            window,
            bigbrotr_core::Class::Paged,
            SessionId(1_000 + u64::from(relay.0)),
            None,
        );
        actors.push(a);
    }
    drop(sink);
    // Live: one new event a second on every relay, of seconds far above the history window, so no history page
    // matches it.
    let live = synthetic_at(60, SYNTHETIC_BASE + 10_000_000);
    let publish = {
        let net = Arc::clone(&net);
        tokio::spawn(async move {
            for e in live.iter().cycle() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                for n in net.iter() {
                    n.publish(0, e.clone());
                }
            }
        })
    };
    // The history reports of the actors; copies are counted by method and dropped. The task gives the count of live
    // session ends.
    let live_copies = Arc::new(AtomicU64::new(0));
    let (history_tx, mut history) = mpsc::unbounded_channel();
    let counted = Arc::clone(&live_copies);
    let drain = tokio::spawn(async move {
        let mut live_ends = 0;
        while let Some(r) = reports.recv().await {
            match r {
                Report::Copy { copy, .. } if copy.method() == Method::Live => {
                    counted.fetch_add(1, Ordering::Relaxed);
                }
                Report::SessionEnd(e) if e.method == Method::Live => live_ends += 1,
                Report::SessionEnd(e) => {
                    let _ = history_tx.send((e.session, Some(e.status)));
                }
                Report::Checkpoint { session, .. } => {
                    let _ = history_tx.send((session, None));
                }
                _ => {}
            }
        }
        live_ends
    });
    // The bytes that each relay's request log proves read by now.
    let read = || -> u64 {
        let now = tokio::time::Instant::now();
        (0..RELAYS)
            .map(|i| {
                let c = net[i].counters(0);
                let asked: Vec<&bigbrotr_replay::Req> = c
                    .reqs
                    .iter()
                    .zip(&c.requests)
                    .filter(|(r, at)| r.filters.iter().any(|f| f.limit != Some(0)) && **at <= now)
                    .map(|(r, _)| r)
                    .collect();
                let answered = asked.len().saturating_sub(1);
                asked[..answered]
                    .iter()
                    .map(|r| answer_events(&corpus, r) * smallest)
                    .sum::<usize>()
            })
            .map(|b| u64::try_from(b).unwrap())
            .sum()
    };
    let mut done = 0;
    while done < RELAYS {
        tokio::select! {
            h = history.recv() => match h.expect("the reports ended") {
                // A spot check step: no ids to check, so it passes.
                (session, None) => actors[usize::try_from(session.0 - 1_001).unwrap()].check(session, Vec::new()),
                (session, Some(status)) => {
                    assert_eq!(status, Status::Ok, "session {session:?}");
                    done += 1;
                }
            },
            () = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
        let elapsed = start.elapsed();
        let allowed = u64::try_from(u128::from(rate) * elapsed.as_millis() / 1_000).unwrap();
        let proved = read();
        assert!(
            proved <= allowed,
            "at {elapsed:?}: {proved} B read, more than {allowed} B"
        );
        assert!(
            elapsed < Duration::from_secs(300),
            "the history did not end in 300 s"
        );
    }
    publish.abort();
    assert!(
        live_copies.load(Ordering::Relaxed) >= u64::try_from(RELAYS).unwrap(),
        "live gave {} copies while history ran",
        live_copies.load(Ordering::Relaxed)
    );
    let total = read();
    let elapsed = start.elapsed();
    assert!(
        u128::from(total) * 1_000 > u128::from(rate) * 2_000,
        "only {total} B proved read: the test does not reach 2 s of the cap"
    );
    assert!(
        elapsed.as_millis() * u128::from(rate) >= u128::from(total) * 1_000,
        "the history took {elapsed:?} for {total} B"
    );
    assert_eq!(
        net_metrics.read_pause_seconds.get(),
        0.0,
        "a live socket waited unread"
    );
    for a in &actors {
        a.stop(Stop::Clean);
    }
    for a in actors {
        a.join().await;
    }
    assert_eq!(
        drain.await.unwrap(),
        RELAYS,
        "a live session ended before the stop"
    );
}

/// The loopback address of relay `i` when each relay has its own (`bandwidth_caps_history`, `OWN_ADDRESS`).
fn relay_ip(i: usize) -> Ipv4Addr {
    Ipv4Addr::new(127, 0, 1, u8::try_from(i + 1).unwrap())
}

/// The address of `r<i>.replay.test` is `relay_ip(i)`.
struct ByName;

impl Resolve for ByName {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        let i = host
            .strip_prefix('r')
            .and_then(|h| h.split_once('.'))
            .and_then(|(i, _)| i.parse().ok())
            .unwrap_or_else(|| panic!("no relay {host}"));
        Ok(vec![IpAddr::V4(relay_ip(i))])
    }
}

/// The events of the corpus that a replay relay answers `req` with, at least: each filter takes its own `limit` of the
/// matching events, and the answer is their union.
fn answer_events(corpus: &[bigbrotr_core::Event], req: &bigbrotr_replay::Req) -> usize {
    req.filters
        .iter()
        .map(|f| {
            let matching = corpus.iter().filter(|e| f.matches(e)).count();
            f.limit.map_or(matching, |l| matching.min(l))
        })
        .max()
        .unwrap_or(0)
}

/// The limits of a configuration with the keys `resources` of its `[resources]` and the start values of every other
/// key.
fn config_with(resources: &str) -> config::Derived {
    static FILES: AtomicU64 = AtomicU64::new(0);
    let seeds = config::seeds::parse(
        "# date: 2027-01-20\n# network_rate: 3000000\n# relays_per_event: 9.69\nwss://relay.damus.io  # 0.178 1\n",
    )
    .unwrap();
    let path = std::env::temp_dir().join(format!(
        "bigbrotr-flow-{}-{}.toml",
        std::process::id(),
        FILES.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(
        &path,
        format!("[collect]\nrelays = [\"wss://relay.damus.io\"]\n\n[resources]\n{resources}\n"),
    )
    .unwrap();
    let checked = config::check(
        &path,
        crate::date::Date::parse_day("2027-01-21").unwrap(),
        Some(Ok(seeds)),
    );
    std::fs::remove_file(&path).unwrap();
    checked.valid.unwrap().1
}

mod alerts;
mod chain;
mod counts;
mod dedupe;
mod evidence;
mod hold;
mod pace;
mod stages;
mod transfer;
