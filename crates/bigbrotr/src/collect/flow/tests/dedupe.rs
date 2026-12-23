//! `bb_store_dedupe_entries` (docs/spec/flow.md#metrics) and `stages.dedupe.entries` of the `collect` part of the
//! `governor` row (docs/spec/flow.md#status): the ids that the dedupe map holds, read once at each tick of collect, the
//! one set point of both. The copies come from a replay relay on the live subscription of an actor, so
//! each id enters the map through the admission stage, as in the role.

use bigbrotr_core::Event;
use bigbrotr_store::dedupe::Window as MapWindow;

use super::*;

/// The new ids that a test publishes in one batch.
const N: usize = 24;
const HOUR_MS: i64 = 3_600_000;

/// A role whose admission stage runs on `stage`, with the actor of one replay relay reading live.
async fn live_role(
    db: &TempDb,
    stage: Arc<dyn store_chain::Clock>,
) -> (Role, bigbrotr_replay::Handle) {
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
    let (relay, url) = relays(db, &net, 1).await.remove(0);
    let wiring = Wiring {
        hot: Hot::Every,
        cold_quota: store_chain::COLD_QUOTA_MAX,
        cold_per_relay: config::COLD_PER_RELAY,
        clock: Arc::new(store_chain::Wall),
        stage,
        checks: false,
        table: None,
    };
    let mut role = Role::start_with(db, Counter::from(0), calm(), wiring).await;
    role.spawn(relay, &url);
    role.live(relay, Status::Open).await;
    (role, net)
}

/// Publishes `events` on the relay, then waits until the stage has sent `copies` copies in all to the chain: the id
/// of each was in the map before its copy went.
async fn publish(role: &Role, net: &bigbrotr_replay::Handle, events: &[Event], copies: usize) {
    for e in events {
        net.publish(0, e.clone());
    }
    let tally = role.tally.clone();
    let copies = u64::try_from(copies).unwrap();
    reached("the copies reach the chain", || async {
        tally.copies() == copies
    })
    .await;
}

/// `bb_store_dedupe_entries` now.
fn gauge(role: &Role) -> usize {
    usize::try_from(role.store_metrics.dedupe_entries.get()).unwrap()
}

/// A tick, then the count that it gave the gauge, which the `collect` part of its `governor` row gives too.
async fn counted(role: &mut Role, db: &TempDb) -> usize {
    role.tick(SystemTime::now()).await;
    let entries = super::stages::part(db).await.stages.dedupe.entries;
    let gauge = gauge(role);
    assert_eq!(entries, Some(u64::try_from(gauge).unwrap()));
    gauge
}

/// Moves the clock of the stage 1 min at a time from `from` on, so that the stage expires the map at each of its
/// ticks, until the map holds `left` ids: an id whose epoch is not acknowledged yet stays to a later pass.
async fn expire_until(role: &Role, clock: &Manual, from: i64, left: usize) {
    clock.set(from);
    let map = Arc::clone(&role.map);
    reached("the ids expired on the clock of the stage", || async {
        clock.set(clock.now() + 60_000);
        admit::read_map(&map).len() == left
    })
    .await;
}

// dedupe::entries_gauge_counts_entered_ids (#2070). Property: after the stage enters N new ids, the gauge and the
// `collect` part of the next tick are N; until that tick it holds no count of the map, as the tick is its one set
// point. A second copy of each id enters none: the tick after gives N again. Source of truth: docs/spec/flow.md#metrics
// (`bb_store_dedupe_entries`, the ids of the map read at collect's 10 s tick); docs/spec/collect.md#dedupe-map (a copy
// of a known id is only a sighting); the N ids that this test publishes, counted by the test. Hostile: the relay sends
// each id twice. Restricted: the stage reads as the SQL user `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn entries_gauge_counts_entered_ids() {
    let db = TempDb::new().await;
    let (mut role, net) = live_role(&db, Arc::new(store_chain::Wall)).await;
    let events = synthetic_at(N, wall_s());
    publish(&role, &net, &events, N).await;
    assert_eq!(gauge(&role), 0, "no tick yet");
    assert_eq!(counted(&mut role, &db).await, N);

    publish(&role, &net, &events, 2 * N).await;
    assert_eq!(
        counted(&mut role, &db).await,
        N,
        "a known id is no new entry"
    );
    role.stop().await;
}

// dedupe::entries_gauge_falls_at_expiry (#2070). Property: after the ids expire on the clock of the stage, the next
// tick gives the smaller count, in the gauge and in the part: the ids that an open window still holds; once that window
// closes and they expire too, the tick gives 0. Between an expiry and the next tick the gauge keeps the count of the
// tick before. Source of truth: docs/spec/collect.md#dedupe-map (fill rule 1: a live copy holds its id 48 h from its
// arrival; fill rule 2: an open window holds the ids of the record in its range); docs/spec/flow.md#metrics; the ids
// that this test publishes, and those of them in the window by their `created_at`, counted by the test. Hostile: the
// clock of the stage jumps 48 h at once. Race: a pass of the expiry before the epoch of the ids is acknowledged keeps
// them (`expire_until`). Restricted: the window is read as the SQL user `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn entries_gauge_falls_at_expiry() {
    let db = TempDb::new().await;
    let clock = Manual::new(now_ms());
    let (mut role, net) = live_role(&db, Arc::new(clock.clone())).await;
    let base = wall_s();
    let events = synthetic_at(N, base);
    publish(&role, &net, &events, N).await;
    assert_eq!(counted(&mut role, &db).await, N);

    // A window over the first half of the seconds of the ids, read from the record once their sightings are in it.
    let (from, to) = (base, base + u64::try_from(N / 2).unwrap());
    let in_window = events
        .iter()
        .filter(|e| (from..to).contains(&e.created_at))
        .count();
    assert!(0 < in_window && in_window < N, "{in_window}");
    reached("the sightings in the record", || async {
        let ids: u64 = db
            .clickhouse()
            .query("SELECT uniqExact(id) FROM sightings")
            .fetch_one()
            .await
            .unwrap();
        ids == u64::try_from(N).unwrap()
    })
    .await;
    let read = MapWindow::read(&db.store_as("collect").await, from, to, &[], true)
        .await
        .unwrap();
    let window = admit::write_map(&role.map).load_window(read);

    // Every copy arrived before this instant: 48 h on, no live hold is left.
    let past_hold = now_ms() + 48 * HOUR_MS;
    expire_until(&role, &clock, past_hold, in_window).await;
    assert_eq!(gauge(&role), N, "no tick since the expiry");
    assert_eq!(counted(&mut role, &db).await, in_window);

    admit::write_map(&role.map).close_window(window);
    expire_until(&role, &clock, clock.now() + 60_000, 0).await;
    assert_eq!(counted(&mut role, &db).await, 0);
    role.stop().await;
}

// dedupe::entries_gauge_keeps_count_while_map_written (#2070). Property: a tick that finds the write guard of the map
// held ends, and the gauge and the part keep the count of the tick before, though the map holds more ids now; the first
// tick after the guard is free gives the count of now. Source of truth: docs/spec/flow.md#status ("The read never waits
// for the map: a tick that finds the map being written keeps the count of the tick before, in the part and in the
// gauge"); the ids that this test publishes, counted by the test. Race: another thread holds the guard, as the stage
// does through a window load, for the whole tick; a tick that waited for it would end only when the guard goes, and
// then with the new count. Restricted: that tick can read no count at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn entries_gauge_keeps_count_while_map_written() {
    let db = TempDb::new().await;
    let (mut role, net) = live_role(&db, Arc::new(store_chain::Wall)).await;
    let events = synthetic_at(2 * N, wall_s());
    publish(&role, &net, &events[..N], N).await;
    assert_eq!(counted(&mut role, &db).await, N);
    publish(&role, &net, &events[N..], 2 * N).await;

    let map = Arc::clone(&role.map);
    let (taken, guard_taken) = oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _guard = admit::write_map(&map);
        taken.send(()).unwrap();
        // A tick that waits for the guard can stall every worker of the runtime, and its timers with them: the guard
        // goes by itself after the deadline, so such a tick reads the new count and fails below, never hangs.
        let _ = released.recv_timeout(DEADLINE);
    });
    guard_taken.await.unwrap();
    assert_eq!(
        counted(&mut role, &db).await,
        N,
        "the count of the tick before"
    );
    release.send(()).unwrap();
    holder.join().unwrap();

    assert_eq!(counted(&mut role, &db).await, 2 * N);
    role.stop().await;
}
