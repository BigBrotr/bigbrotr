//! The line of the stage on PostgreSQL (docs/spec/collect.md#wanted-line): its order, and the
//! bounds on what a NIP-77 session adds to `wanted`.

use bigbrotr_store::governor::Neg;

use super::*;

/// Whether a statement on `wanted` waits for the lock that `db.postgres()` holds.
async fn waits_on_lock(db: &TempDb) -> bool {
    db.postgres()
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE relation = 'wanted'::regclass AND NOT granted)",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

// Property: the `wanted` row of a need id is on disk before the read of the announcers of a body of that id that came
// after it, so the announcer gets its `neg` sighting and loses its row, also when the body and the end of the session
// come while PostgreSQL holds the insert. Race: the three reports in that order, with the insert held by a lock on the
// table; while it is held, the copy and a W above its receive time are acknowledged. Hostile: the need list names the
// id twice. Source of truth: docs/spec/collect.md#nip77 ("When a body arrives"); `pg_locks`; `sightings` and `wanted`,
// read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_on_disk_before_a_later_body_reads() {
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let b = relay(&db, "wss://b.example").await;
    let now = now_ms();
    let e = synthetic_at(1, u64::try_from(now / 1_000).unwrap()).remove(0);
    let (hub, _toward, _) = Hub::new();
    hub.run(SessionId(3), a, Some(Sums::default()));
    let wall = Arc::new(chain::Wall);
    let mut run = Run::start_on(&db, 8, None, Vec::new(), wall, Some(hub.clone())).await;
    run.send(open(1, b, Method::Live, "{}", now)).await;
    run.send(open(3, a, Method::Neg, "{}", now)).await;

    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE wanted IN SHARE MODE")
        .await
        .unwrap();
    run.send(need_list(3, &[e.id, e.id])).await;
    run.until("the insert held", || waits_on_lock(&db)).await;
    let recv = now_ms();
    run.send(copy(&e, b, 1, Method::Live, recv)).await;
    run.send(end_with(3, a, Method::Neg, (now, recv), 0, BTreeMap::new()))
        .await;
    let acks = run.acks.clone();
    run.until("the copy and a W above it acknowledged", || async {
        sightings_of(&db, &e).await == 1 && acks.live.borrow().is_some_and(|a| a.w_ms > recv)
    })
    .await;
    assert!(waits_on_lock(&db).await, "the insert is still held");
    db.postgres().batch_execute("COMMIT").await.unwrap();
    run.until("A's neg sighting, its row gone", || async {
        let neg = format!(
            "SELECT count() FROM sightings WHERE relay = {} AND method = 'neg'",
            a.0
        );
        let rows: i64 = db
            .postgres()
            .query_one("SELECT count(*) FROM wanted", &[])
            .await
            .unwrap()
            .get(0);
        count(&db, &neg).await == 1 && rows == 0
    })
    .await;
    let (stage, chain, _) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();
}

/// The need ids in the line, by session.
fn lined(s: &Stage) -> Vec<(u64, usize)> {
    let wants = s.line.iter().filter_map(|step| match step {
        Step::Want { session, ids, .. } => Some((session.0, ids.len())),
        _ => None,
    });
    wants.collect()
}

fn ids(from: u8, to: u8) -> Vec<EventId> {
    (from..to).map(|n| EventId([n; 32])).collect()
}

/// Runs the read of the need list that came last, and leaves the steps before it in the line.
async fn answer_list(s: &mut Stage) {
    let before: Vec<Step> = s.line.drain(..s.line.len() - 1).collect();
    let read = s.next_statement().await.ok().unwrap().unwrap();
    let answer = read.await;
    assert!(s.executed(answer).await.is_ok());
    for step in before.into_iter().rev() {
        s.line.push_front(step);
    }
}

/// The answer to the need list `ids` of the piece `window`: taken, its ids without a body, the room left. What it adds to
/// the line stays there.
async fn took(s: &mut Stage, n: u64, window: Window, ids: &[EventId]) -> (bool, u64, u64) {
    let (need, took) = piece(n, window, u64::try_from(ids.len()).unwrap(), ids);
    assert!(s.report(need).await.is_ok());
    answer_list(s).await;
    let took = took.await.unwrap();
    (took.taken, took.wanted, took.room)
}

// Property: the stage takes a piece whole or not at all, and says what room is left: that of the cap of its relay, of the
// need ids that wait for PostgreSQL, and none while the governor holds `wanted`. An id whose body the map holds takes no
// room, nor one that the session wants already. A piece of one second is taken past the room, up to 2,500 ids.
// Restricted: each bound reached, exactly and by one id. Race: the governor holds between two pieces of a session that
// runs, and lets go before the third. Hostile: a list that names an id twice. Source of truth: the numbers of each case,
// by hand from docs/spec/collect.md#wanted-room.
#[tokio::test]
async fn pieces_past_the_room_are_not_taken() {
    let (a, b) = (RelayId(1), RelayId(2));
    let map: SharedMap = Arc::default();
    let (mut s, _chain, hub, _toward) = hub_stage(&map, Vec::new());
    let (neg, governor) = watch::channel(Neg::MayStart);
    s.bounds = Bounds {
        rows: WantedRows {
            total: 50,
            per_relay: 10,
        },
        neg: governor,
    };
    // `want` adds every id of a list.
    s.want = Arc::new(|_, ids| Box::pin(async move { u64::try_from(ids.len()).unwrap() }));

    // A has 6 rows: 4 ids fill its cap, and a known id takes no room.
    s.board.wanted(a, 6);
    neg_session(&mut s, &hub, 7, a).await;
    let held = synthetic(1);
    known(&map, &held);
    let names = [&ids(1, 5)[..], &[held[0].id], &ids(1, 2)].concat();
    let five = [&ids(1, 5)[..], &ids(9, 10)].concat();
    assert_eq!(took(&mut s, 7, ALL, &five).await, (false, 5, 4));
    assert_eq!(lined(&s), [], "nothing of a piece that was not taken");
    assert_eq!(took(&mut s, 7, ALL, &names).await, (true, 4, 0));
    assert_eq!(lined(&s), [(7, 4)]);
    assert!(s.line_out().await.is_ok());
    let again = [&ids(1, 5)[..], &[held[0].id]].concat();
    assert_eq!(took(&mut s, 7, ALL, &again).await, (true, 0, 0));
    assert_eq!(took(&mut s, 7, ALL, &ids(5, 6)).await, (false, 1, 0));

    // The rows of the last session count for the next one of A, before the runner counts them.
    neg_session(&mut s, &hub, 12, a).await;
    assert_eq!(took(&mut s, 12, ALL, &ids(6, 7)).await, (false, 1, 0));

    // The governor holds during a session of B.
    neg_session(&mut s, &hub, 9, b).await;
    assert_eq!(took(&mut s, 9, ALL, &ids(10, 12)).await, (true, 2, 6));
    neg.send_replace(Neg::Hold);
    assert_eq!(took(&mut s, 9, ALL, &ids(12, 14)).await, (false, 2, 0));
    assert_eq!(took(&mut s, 9, ALL, &[held[0].id]).await, (true, 0, 0));
    neg.send_replace(Neg::MayStart);
    assert_eq!(took(&mut s, 9, ALL, &ids(14, 15)).await, (true, 1, 5));
    assert_eq!(lined(&s), [(9, 2), (9, 1)]);

    // PostgreSQL takes nothing: the 3 ids that wait and 7 of C fill the line for D too. 7 is also the cap of C: a fifth
    // of the 37 rows that the 10 of A and the 3 of B leave.
    let (c, d) = (RelayId(3), RelayId(4));
    neg_session(&mut s, &hub, 10, c).await;
    neg_session(&mut s, &hub, 11, d).await;
    assert_eq!(took(&mut s, 10, ALL, &ids(20, 27)).await, (true, 7, 0));
    assert_eq!(took(&mut s, 11, ALL, &ids(30, 31)).await, (false, 1, 0));
    assert_eq!(lined(&s), [(9, 2), (9, 1), (10, 7)]);
    assert!(s.line_out().await.is_ok());

    // One second of B, which has room for 5.
    let second = Window { t_from: 7, t_to: 8 };
    let many = |n: u32| {
        let id = |i: u32| EventId(std::array::from_fn(|b| i.to_be_bytes()[b % 4]));
        (1 << 20..(1 << 20) + n).map(id).collect::<Vec<_>>()
    };
    let room = took(&mut s, 9, second, &many(2_501)).await;
    assert_eq!((room.0, room.1), (false, 2_501));
    assert!(room.2 > 0);
    assert_eq!(
        took(&mut s, 9, second, &many(2_500)).await,
        (true, 2_500, 0)
    );
    let more = [&many(2_500)[..], &ids(40, 41)].concat();
    assert_eq!(took(&mut s, 9, second, &more).await, (false, 1, 0));
}

// Property: the set of the relay counts each id once, over the pieces of a session: an id without a body in the first
// piece that names it, a known one only in the piece of its `created_at`; the sightings and the need sample hold it once
// too. An id of the set that is in no list, as both sides have it, counts where the relay named the size of its set.
// Hostile: a relay that names each of its ids again in every piece. Source of truth: the sets of the two pieces, by hand.
#[tokio::test]
async fn ids_of_two_pieces_count_once() {
    let r = RelayId(1);
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, _toward) = hub_stage(&map, Vec::new());
    s.want = Arc::new(|_, ids| Box::pin(async move { u64::try_from(ids.len()).unwrap() }));
    let mut events = synthetic(4);
    events.sort_by_key(|e| e.created_at);
    known(&map, &events);
    let at = events[2].created_at;
    let (low, high) = (Window { t_to: at, ..ALL }, Window { t_from: at, ..ALL });
    assert!(events[..2].iter().all(|e| low.contains(e.created_at)));
    assert!(events[2..].iter().all(|e| high.contains(e.created_at)));
    hub.run(SessionId(7), r, Some(Sums::default()));
    assert!(
        s.report(open(7, r, Method::Neg, "{}", now_ms()))
            .await
            .is_ok()
    );
    let known_ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    let named = [&known_ids[..], &ids(1, 4)].concat();
    // 10 more in the upper piece that both sides have, 20 in the lower one.
    for (window, remote) in [(high, 17), (low, 27)] {
        let (need, took) = piece(7, window, remote, &named);
        assert!(s.report(need).await.is_ok());
        answer_list(&mut s).await;
        assert!(took.await.unwrap().taken);
    }
    let (reply, given) = oneshot::channel();
    let samples = Report::Samples {
        session: SessionId(7),
        window: ALL,
        cut: false,
        reply,
    };
    assert!(s.report(samples).await.is_ok());
    let sorted = |mut ids: Vec<EventId>| {
        ids.sort_unstable();
        ids
    };
    assert_eq!(sorted(given.await.unwrap().need), sorted(known_ids.clone()));
    assert!(s.line_out().await.is_ok());
    assert!(s.report(neg_end(7, r, Status::Ok)).await.is_ok());
    let mut sighted = Vec::new();
    while let Some(item) = chain.try_recv() {
        if let Item::Announced { id, .. } = item {
            sighted.push(id.id());
        }
    }
    assert_eq!(sorted(sighted), sorted(known_ids));
    let counter = prometheus_client::metrics::counter::Counter::default();
    let end = hub.tally(SessionId(7)).unwrap();
    // 30 of both sides, 4 known and 3 without a body.
    assert_eq!(end.end(Status::Ok, ALL, 0, &counter).remote_ids, 37);
}

// Property: the bodies that come while PostgreSQL is slow share the reads of their announcers, 500 ids to a read, and
// each still gets its rows, in the order in which the bodies came. Race: 1,200 bodies come before the first read
// starts. They count as waiting until the chain has their deletes, so the sweep reads no page (`Hub::page`), and the
// sweep leaves their rows until an epoch holds the deletes. Source of truth: 1,200 = 500 + 500 + 200; the size of a
// batch of docs/spec/collect.md#sweep; the items this test reads off the chain's channel.
#[tokio::test]
async fn waiting_bodies_share_a_read() {
    let events = synthetic(1_200);
    let map: SharedMap = Arc::default();
    let (f, server) = (RelayId(3), RelayId(9));
    let (mut s, mut chain, hub, _toward) = hub_stage(&map, vec![f]);
    let (items, mut all) = mpsc::unbounded_channel();
    let drain = tokio::spawn(async move {
        while let Some(i) = chain.recv().await {
            items.send(i).unwrap();
        }
    });
    let reads: Arc<std::sync::Mutex<Vec<usize>>> = Arc::default();
    let (role, sizes) = (Arc::clone(&s.announcers), Arc::clone(&reads));
    s.announcers = Arc::new(move |ids, refetched| {
        sizes.lock().unwrap().push(ids.len());
        role(ids, refetched)
    });
    known(&map, &events);
    for e in &events {
        hub.state().leaves(std::iter::once(&e.id));
        s.rows(vec![body_of(e, server)]);
    }
    assert!(!hub.page(1_200), "1,200 wait");
    assert!(hub.page(1_201));
    assert!(s.line_out().await.is_ok());
    drop(s);
    drain.await.unwrap();
    assert_eq!(*reads.lock().unwrap(), [500, 500, 200]);
    assert!(hub.page(1), "none waits");
    let ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    assert_eq!(hub.leaving(&ids).len(), 1_200, "no epoch holds the deletes");
    let mut announced = Vec::new();
    while let Some(i) = all.recv().await {
        if let Item::Announced { id, relay, .. } = i {
            assert_eq!(relay, f);
            announced.push(id.id());
        }
    }
    assert!(announced.iter().eq(events.iter().map(|e| &e.id)));
}

// Property: the sweep leaves the row of an id whose delete the stage sent until an epoch holds the delete, and the
// chain of history keeps the delete back while live has a body of the id that it has not acknowledged. So one epoch of
// history tells nothing before one of live, and then only one with a W sent after that acknowledgement; a cold row of
// the relay in the lane, received before the delete, holds each step. Source of truth: docs/spec/flow.md#lanes and
// docs/spec/collect.md#sweep.
#[tokio::test]
async fn sweep_leaves_a_delete_that_waits_for_live() {
    let map: SharedMap = Arc::default();
    let f = RelayId(3);
    let (mut s, _chain, hub, _toward) = hub_stage(&map, vec![f]);
    let cold = Lanes::each(|_| watch::Sender::new(ColdBytes::default()));
    s.cold = Lanes::each(|lane| cold.of(lane).subscribe());
    s.clock = Arc::new(Manual::new(1_500));
    let e = &synthetic(1)[0];
    known(&map, std::slice::from_ref(e));
    s.advance(1_000).await.ok().unwrap();
    hub.state().leaves(std::iter::once(&e.id));
    s.rows(vec![body_of(e, RelayId(9))]);
    assert!(s.line_out().await.is_ok());

    let leaves = |s: &mut Stage, lane: Lane, w_ms: i64| {
        s.confirm(lane, w_ms);
        hub.state().leaving.contains_key(&e.id)
    };
    let pin = |lane, at_ms: Option<i64>| {
        cold.of(lane)
            .send_modify(|c| c.pinned = at_ms.map(|at| (f, at)).into_iter().collect());
    };
    s.advance(2_000).await.ok().unwrap();
    assert!(leaves(&mut s, Lane::Bulk, 2_000), "live has not written");
    assert!(
        leaves(&mut s, Lane::Live, 1_000),
        "sealed before the delete"
    );
    pin(Lane::Live, Some(1_400));
    assert!(leaves(&mut s, Lane::Live, 2_000), "a cold row of live");
    pin(Lane::Live, None);
    assert!(leaves(&mut s, Lane::Live, 2_000), "history has the delete");
    assert!(
        leaves(&mut s, Lane::Bulk, 2_000),
        "sealed before live wrote"
    );
    s.advance(3_000).await.ok().unwrap();
    pin(Lane::Bulk, Some(1_400));
    assert!(leaves(&mut s, Lane::Bulk, 3_000), "a cold row of history");
    pin(Lane::Bulk, None);
    assert!(!leaves(&mut s, Lane::Bulk, 3_000), "an epoch holds it");
}
