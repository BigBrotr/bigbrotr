//! `bb_store_dedupe_entries` (docs/spec/flow.md#metrics) and `stages.dedupe.entries` of the `collect` part of the
//! `governor` row (docs/spec/flow.md#status): the ids that the dedupe map holds, read once at each tick of collect, the
//! one set point of both. The copies come from a replay relay on the live subscription of an actor, so
//! each id enters the map through the admission stage, as in the role.

use bigbrotr_core::Event;
use bigbrotr_store::dedupe::Recent;

use super::*;

/// The new ids that a test publishes in one batch.
const N: usize = 24;

/// A role whose admission stage runs on `stage`, with the actor of one replay relay reading live.
pub(super) async fn live_role(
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

// dedupe::entries_gauge_counts_entered_ids (#2070). Property: after the stage enters N new ids, the gauge and the
// `collect` part of the next tick are N; until that tick it holds no count of the map, as the tick is its one set
// point. A second copy of each id enters none: the tick after gives N again. When ids leave the map, the next tick
// gives the smaller count. Source of truth: docs/spec/flow.md#metrics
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

    *admit::write_map(&role.map) = Recent::default();
    assert_eq!(gauge(&role), N, "no tick since");
    assert_eq!(counted(&mut role, &db).await, 0);
    role.stop().await;
}
