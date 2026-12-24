//! Which copies take a fallback read (docs/spec/collect.md#proven-ranges, #dedupe-map), with the stage as the role runs
//! it on the engines of compose.yaml.

use bigbrotr_store::dedupe::{load_live, open_window};

use super::*;

/// The `Settings` value of the read method of each fallback read that the user `collect` sent, once there are at least
/// `n`.
async fn reads(db: &TempDb, n: usize) -> Vec<String> {
    db.query_log(
        "SELECT Settings['local_filesystem_read_method'] FROM system.query_log WHERE current_database = ? \
         AND type = 'QueryFinish' AND query_kind = 'Select' AND endsWith(user, '_collect') \
         AND startsWith(query, 'SELECT kind, pubkey, created_at, id, min(ins)')",
        n,
    )
    .await
}

// collect::new_event_takes_no_read. Property: a new event of the live range, a new history event of an open window, and a
// history copy that comes while the first load of its window runs are written with no fallback read; that last one waits
// for the end of the load. A new event of a recovery `req` dated in no proven range takes one, with the read method
// `pread`. `unproven_share` is its part of the new events. Source of truth: docs/spec/collect.md#proven-ranges and
// #dedupe-map ("Fallback read"), docs/spec/flow.md#status (`unproven`); the reads of `system.query_log` with their
// `Settings`; the events this test sends. Race: the read of the old event goes on beside the load of the window.
// Restricted: the stage and the loads run as the SQL user `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_event_takes_no_read() {
    const DAY_S: u64 = 86_400;
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let now = now_ms();
    let now_s = u64::try_from(now / 1_000).unwrap();
    let (hub, _toward, _) = Hub::new();
    let clock = Arc::new(chain::Wall);
    let mut run = Run::start_on(&db, 8, None, Vec::new(), clock, Some(hub.clone())).await;
    let store = db.store_as("collect").await;
    load_live(&store, &run.map, now).await.unwrap();
    hub.run(SessionId(3), a, None);
    run.send(open(2, a, Method::Live, "{}", now)).await;
    run.send(open(3, a, Method::Req, "{}", now)).await;
    run.send(open(4, a, Method::Req, "{}", now)).await;
    let at = |days: u64| synthetic_at(1, now_s - days * DAY_S).remove(0);
    let window = |e: &Event| (e.created_at, e.created_at + 60);
    let stored = async |e: &Event| {
        let sql = format!(
            "SELECT count() FROM events WHERE id = unhex('{}')",
            hex::encode(e.id.0)
        );
        count(&db, &sql).await == 1
    };

    let (live, walked, loading, old) = (at(0), at(20), at(30), at(40));
    run.send(copy(&live, a, 2, Method::Live, now)).await;
    open_window(&store, &run.map, window(&walked), &[a], true, 8)
        .await
        .unwrap();
    run.send(copy(&walked, a, 3, Method::Req, now)).await;
    run.until("the two bodies", || async {
        stored(&live).await && stored(&walked).await
    })
    .await;
    assert_eq!(reads(&db, 0).await.len(), 0);

    let map = Arc::clone(&run.map);
    let relays = [a];
    let load = open_window(&store, &map, window(&loading), &relays, true, 8);
    tokio::pin!(load);
    // The first poll takes the range and sends the read; the next one comes after the read of the old event.
    tokio::select! {
        biased;
        _ = load.as_mut() => panic!("a load with no read"),
        () = std::future::ready(()) => {}
    }
    run.send(copy(&loading, a, 3, Method::Req, now)).await;
    run.send(copy(&old, a, 4, Method::Req, now)).await;
    run.until("the body of the old event", || async { stored(&old).await })
        .await;
    assert_eq!(run.metrics.fallback_queue.get(), 1);
    assert!(!stored(&loading).await);
    load.await.unwrap();
    run.until("the body that waited for the load", || async {
        stored(&loading).await
    })
    .await;
    assert_eq!(reads(&db, 1).await, ["pread"]);
    let c = run.tally.collect(now, &stages::Reading::default());
    assert_eq!(c.stages.dedupe.unproven_share, Some(0.25));
    let (stage, chain, metrics) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();
    assert_eq!(verdicts(&metrics, "new"), 4);
    assert_eq!(reads(&db, 1).await.len(), 1);
}

// Property: a fallback read starts at most once a second, and takes every copy that came since; the last ones, when no
// more copy comes, go at once. A copy that the map tells by then takes none. Source of truth:
// docs/spec/collect.md#dedupe-map ("Fallback read"); the clock of the test runtime, held.
#[tokio::test(start_paused = true)]
async fn one_read_a_second() {
    let relay = RelayId(1);
    let map: SharedMap = Arc::default();
    let (mut s, _chain, _hub, _toward) = hub_stage(&map, Vec::new());
    let events = synthetic(5);
    s.report(open(2, relay, Method::Req, "{}", 1_000))
        .await
        .ok()
        .unwrap();
    let came = async |s: &mut Stage, e: &Event| {
        s.report(copy(e, relay, 2, Method::Req, 1_000))
            .await
            .ok()
            .unwrap();
    };
    let read = async |s: &mut Stage, last: bool| s.next_read(last).await.ok().unwrap().is_some();
    came(&mut s, &events[0]).await;
    assert!(read(&mut s, false).await);
    s.answered(Default::default()).await.ok().unwrap();
    came(&mut s, &events[1]).await;
    assert!(!read(&mut s, false).await);
    tokio::time::advance(Duration::from_millis(999)).await;
    came(&mut s, &events[2]).await;
    // Entered by another copy meanwhile.
    came(&mut s, &events[0]).await;
    assert!(!read(&mut s, false).await);
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(read(&mut s, false).await);
    assert_eq!(ids_of(&s.asked), [events[1].id, events[2].id]);
    s.answered(Default::default()).await.ok().unwrap();
    came(&mut s, &events[3]).await;
    assert!(!read(&mut s, false).await && read(&mut s, true).await);
    s.answered(Default::default()).await.ok().unwrap();
}

// Property: the body of a refetch takes the read of `events` also where the map tells its id with none: in a proven
// range, where the map calls an id that a prune removed a new event, and in a window whose first load still runs, with no
// wait for the load. `events` holds neither body, so nothing is written, the map gets no entry, and the rows of both ids
// go. Source of truth: docs/spec/collect.md#refetch ("An id with no stored body any more, as after a prune, writes
// nothing"; "The stage reads the stored level of each body that a refetch asked, also when the map knows the id").
#[tokio::test]
async fn refetched_body_takes_the_read_in_a_proven_range() {
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let store = db.store_as("collect").await;
    let map: SharedMap = Arc::default();
    let now = now_ms();
    let now_s = u64::try_from(now / 1_000).unwrap();
    load_live(&store, &map, now).await.unwrap();
    let pruned = synthetic_at(1, now_s).remove(0);
    let loading = synthetic_at(1, now_s - 30 * 86_400).remove(0);
    let range = (loading.created_at, loading.created_at + 60);
    let relays = [a];
    let load = open_window(&store, &map, range, &relays, true, 8);
    tokio::pin!(load);
    // The first poll takes the range and sends the read, whose answer nobody takes yet.
    tokio::select! {
        biased;
        _ = load.as_mut() => panic!("a load with no read"),
        () = std::future::ready(()) => {}
    }

    let (mut s, mut chain, hub, _toward) = hub_stage(&map, Vec::new());
    hub.refetch(SessionId(3));
    for e in [&pruned, &loading] {
        s.report(copy(e, a, 3, Method::Req, now))
            .await
            .ok()
            .unwrap();
    }
    let tells = |e: &Event| read_map(&map).lookup(&e.id, e.created_at);
    assert_eq!((tells(&pruned), tells(&loading)), (Seen::New, Seen::Unsure));
    assert!(s.next_read(false).await.ok().unwrap().is_some());
    assert_eq!(ids_of(&s.asked), [pruned.id, loading.id]);
    s.answered(Default::default()).await.ok().unwrap();
    assert_eq!((tells(&pruned), tells(&loading)), (Seen::New, Seen::Unsure));
    let came: Vec<EventId> = hub.state().came.iter().map(|b| b.id).collect();
    assert_eq!(came, [pruned.id, loading.id]);
    while let Ok(item) = chain.try_recv() {
        assert!(!matches!(item, Item::Copy(..) | Item::Raised(..)));
    }
    load.await.unwrap();
}
