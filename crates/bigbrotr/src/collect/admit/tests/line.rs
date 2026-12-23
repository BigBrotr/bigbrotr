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
    hub.run(SessionId(3), a, true);
    let wall = Arc::new(chain::Wall);
    let mut run = Run::start_on(&db, 8, None, Vec::new(), wall, Some(hub.clone())).await;
    run.send(open(1, b, Method::Live, "{}", now)).await;
    run.send(open(3, a, Method::Neg, "{}", now)).await;

    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE wanted IN SHARE MODE")
        .await
        .unwrap();
    run.send(Report::Need {
        session: SessionId(3),
        ids: vec![e.id, e.id],
        room: bigbrotr_net::neg::ListPermit::default(),
    })
    .await;
    let recv = now_ms();
    run.send(copy(&e, b, 1, Method::Live, recv)).await;
    run.send(end_with(3, a, Method::Neg, (now, recv), 0, BTreeMap::new()))
        .await;
    let acks = run.acks.clone();
    run.until("the copy and a W above it acknowledged", || async {
        sightings_of(&db, &e).await == 1 && acks.borrow().is_some_and(|a| a.w_ms > recv)
    })
    .await;
    assert!(waits_on_lock(&db).await, "the insert is held");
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

/// The end of the session `n` that its actor ended `ok`, as the runner takes it from the Tally.
fn judged(hub: &Hub, n: u64) -> (Status, bool) {
    let window = Window { t_from: 1, t_to: 9 };
    let counter = prometheus_client::metrics::counter::Counter::default();
    let end = hub.tally(SessionId(n)).unwrap();
    let end = end.end(Status::Ok, window, &counter);
    (end.status, end.window == window)
}

fn ids(from: u8, to: u8) -> Vec<EventId> {
    (from..to).map(|n| EventId([n; 32])).collect()
}

// Property: a session adds rows only while its relay is below the cap, `wanted` is not above the bound of the governor
// and the need ids that wait for PostgreSQL are below the cap. The ids past that are not kept, and the session covers
// nothing, so a later one asks its window again; one that needs no more than the room covers its window. An id whose
// body the map holds takes no room. Restricted: each cap reached, exactly and by one id. Race: the governor holds
// between two pieces of a session that runs, and lets go before the third: the third adds rows, the session still
// covers nothing. Source of truth: the numbers of each case, by hand from docs/spec/collect.md#wanted-room.
#[tokio::test]
async fn need_ids_past_the_room_are_not_kept() {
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
    need_of(&mut s, 7, &[&ids(1, 5)[..], &[held[0].id]].concat()).await;
    assert_eq!(lined(&s), [(7, 4)]);
    assert!(s.line_out().await.is_ok());
    need_of(&mut s, 7, &[held[0].id]).await;
    assert_eq!(judged(&hub, 7), (Status::Ok, true), "exactly at the cap");

    // One id more than the room, which the rows on disk filled. The runner counted 6 again, as rows left.
    s.board.wanted(a, 6);
    neg_session(&mut s, &hub, 8, a).await;
    need_of(&mut s, 8, &ids(1, 5)).await;
    assert!(s.line_out().await.is_ok());
    need_of(&mut s, 8, &ids(5, 6)).await;
    assert_eq!(lined(&s), []);
    assert_eq!(judged(&hub, 8), (Status::NoCredit, false));

    // The rows of the last session count for the next one of A, before the runner counts them.
    neg_session(&mut s, &hub, 12, a).await;
    need_of(&mut s, 12, &ids(6, 7)).await;
    assert_eq!(judged(&hub, 12), (Status::NoCredit, false));

    // The governor holds during a session of B.
    neg_session(&mut s, &hub, 9, b).await;
    need_of(&mut s, 9, &ids(10, 12)).await;
    neg.send_replace(Neg::Hold);
    need_of(&mut s, 9, &ids(12, 14)).await;
    neg.send_replace(Neg::MayStart);
    need_of(&mut s, 9, &ids(14, 15)).await;
    assert_eq!(lined(&s), [(9, 2), (9, 1)]);
    assert_eq!(judged(&hub, 9), (Status::NoCredit, false));

    // PostgreSQL takes nothing: the 3 ids that wait and 7 of C fill the line for D too. 7 is also the cap of C: a fifth
    // of the 37 rows that the 10 of A and the 3 of B leave.
    let (c, d) = (RelayId(3), RelayId(4));
    neg_session(&mut s, &hub, 10, c).await;
    neg_session(&mut s, &hub, 11, d).await;
    need_of(&mut s, 10, &ids(20, 27)).await;
    need_of(&mut s, 11, &ids(30, 31)).await;
    assert_eq!(lined(&s), [(9, 2), (9, 1), (10, 7)]);
    assert_eq!(judged(&hub, 10), (Status::Ok, true));
    assert_eq!(judged(&hub, 11), (Status::NoCredit, false));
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
        s.rows(vec![body_of(e, server)], Vec::new());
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
