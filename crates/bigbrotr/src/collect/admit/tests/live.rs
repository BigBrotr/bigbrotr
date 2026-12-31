//! Live beside history: neither the known read, nor a channel of history that is full, nor a live channel that is never
//! empty holds a live copy or W.

use super::*;
use bigbrotr_core::clock;

/// Waits for a W at or past the receive time of the live copy `e`: no epoch has one before the copy is written.
async fn covered(run: &mut Run, db: &TempDb, e: &Event, recv_ms: i64) {
    run.until("a W past the live copy", async || w_ms(db).await >= recv_ms)
        .await;
    assert_eq!(sightings_of(db, e).await, 1);
}

// Property: while a known read of history never answers and the channel of history was full, a live copy of an event that
// nobody knows is written and acknowledged, and W passes it. Once the read answers, every history copy is written.
// Source of truth: docs/spec/flow.md#path ("Live
// first") and the copies sent here.
#[tokio::test]
async fn history_never_pauses_live() {
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let gate = Arc::new(Semaphore::new(0));
    let mut run = Run::start(&db, 8, Some(Arc::clone(&gate)), Vec::new()).await;
    let now = clock::now_ms();
    let events = synthetic(80);
    let (live, history) = events.split_first().unwrap();
    let mut old = history.iter();
    run.history
        .send(open(3, a, Method::Req, "{}", now))
        .await
        .unwrap();
    let first = copy(old.next().unwrap(), a, 3, Method::Req, now);
    run.history.send(first).await.unwrap();
    let metrics = run.metrics.clone();
    let asked = async || {
        while metrics.known_queue.get() != 1 {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(DEADLINE, asked()).await.unwrap();
    // The read of that copy is held now, and the channel fills.
    let mut sent = 1;
    while run.history.capacity() > 0 {
        let more = copy(old.next().unwrap(), a, 3, Method::Req, now);
        run.history.send(more).await.unwrap();
        sent += 1;
    }
    run.send(open(2, a, Method::Live, r#"{"limit":0}"#, now))
        .await;
    let recv_ms = clock::now_ms();
    run.send(copy(live, a, 2, Method::Live, recv_ms)).await;
    covered(&mut run, &db, live, recv_ms).await;
    let seen = async || count(&db, "SELECT uniqExact(id) FROM events").await;
    assert_eq!(seen().await, 1);

    gate.add_permits(Semaphore::MAX_PERMITS);
    run.until("every history copy", async || seen().await == 1 + sent)
        .await;
}

// Property: a report of live goes before every report of history that came first, however many wait. Source of truth:
// docs/spec/flow.md#live-first; the order in which the rows reach the chain.
#[tokio::test]
async fn live_goes_first() {
    let (items, mut chain) = testkit::rows();
    let (sinks, inbox) = Inbox::new(16);
    let a = RelayId(1);
    for id in 10..26 {
        let r = open(id, a, Method::Req, "{}", 1_000);
        sinks.history.send(r).await.unwrap();
    }
    let r = open(1, a, Method::Live, r#"{"limit":0}"#, 1_000);
    sinks.live.send(r).await.unwrap();
    let acks_tx = Lanes::each(|_| watch::Sender::new(None));
    let acks = Lanes::each(|lane| acks_tx.of(lane).subscribe());
    let (_stop, stopping) = oneshot::channel();
    tokio::spawn(stage(inbox, items, acks, bare(), stopping));
    let mut first = None;
    while first.is_none()
        && let Some(item) = chain.recv().await
    {
        if let Item::Session(row, ..) = item {
            first = Some(row.id);
        }
    }
    assert_eq!(first, Some(SessionId(1)));
}

// Property: a lane whose chain takes nothing stops the reads of its own channel once its queue is full, so the rows in
// RAM stay bounded, and a report of the other channel still goes to its chain; in both directions. Source of truth:
// docs/spec/flow.md#lanes; the reports sent here, 3,000 at most, against the 1,000 rows and the 16 reports that may
// wait.
#[tokio::test]
async fn a_full_lane_stops_only_its_own_channel() {
    let db = TempDb::new().await;
    let a = RelayId(1);
    for (full, free) in [(Lane::Live, Lane::Bulk), (Lane::Bulk, Lane::Live)] {
        // Nothing reads the queues.
        let (rows, _items) = chain::queues(&db.writers().await);
        let (sinks, inbox) = Inbox::new(16);
        let (hub, _toward, _checks) = Hub::new();
        let admission = Admission {
            hub: Some(hub.clone()),
            ..bare()
        };
        let acks_tx = Lanes::each(|_| watch::Sender::new(None));
        let acks = Lanes::each(|lane| acks_tx.of(lane).subscribe());
        let (_stop, stopping) = oneshot::channel();
        let stage = tokio::spawn(stage(inbox, rows.clone(), acks, admission, stopping));
        let sink = |lane| match lane {
            Lane::Live => &sinks.live,
            Lane::Bulk => &sinks.history,
        };
        let report = |lane, id| match lane {
            Lane::Live => open(id, a, Method::Live, r#"{"limit":0}"#, 1_000),
            Lane::Bulk => {
                hub.run(SessionId(id));
                open(id, a, Method::Req, "{}", 1_000)
            }
        };
        let mut sent = 0;
        while sink(full).capacity() > 0 || rows.queued(full) < 1_000 {
            if sink(full).capacity() > 0 {
                sent += 1;
                assert!(sent < 3_000, "{full:?}: its channel never fills");
                sink(full).try_send(report(full, sent)).unwrap();
            }
            tokio::task::yield_now().await;
        }
        // More than its channel holds: each send past the 16th waits for a read of the stage.
        for id in 9_000..9_050 {
            sink(free).send(report(free, id)).await.unwrap();
        }
        assert!(rows.queued(full) < 1_100, "{full:?}");
        stage.abort();
    }
}

// Property: the `neg` sightings of a session whose samples passed go to the writer in parts: while its chain takes nothing
// at most two parts wait in the queue, whatever number of ids the relay listed, the account of history holds the others,
// and live goes on. A stop waits for them: each goes out once, then the final row, `ok`. So a kill between two parts leaves
// the session open, and its row covers nothing. Source of truth: docs/spec/flow.md#hand; the ids that the test lists.
#[tokio::test]
async fn a_large_set_goes_in_parts() {
    const IDS: u64 = 10 * 1_000 + 1;
    let db = TempDb::new().await;
    let a = RelayId(1);
    let (rows, items) = chain::queues(&db.writers().await);
    let (sinks, inbox) = Inbox::new(16);
    // With no runner behind its checks the stage gives the samples itself.
    let (hub, mut toward, _) = Hub::new();
    let account = Account::default();
    let hub = hub.with_account(account.clone());
    let listed: Vec<KnownId> = (0..IDS).map(|n| testkit::known_id(n, 1 + n)).collect();
    let ids: Vec<EventId> = listed.iter().map(KnownId::id).collect();
    let admission = Admission {
        hub: Some(hub.clone()),
        listed: Arc::new(move |_, _| {
            let listed = listed.clone();
            Box::pin(async move { listed })
        }),
        ..bare()
    };
    let acks_tx = Lanes::each(|_| watch::Sender::new(None));
    let acks = Lanes::each(|lane| acks_tx.of(lane).subscribe());
    let (stop, stopping) = oneshot::channel();
    let stage = tokio::spawn(stage(inbox, rows.clone(), acks, admission, stopping));

    // The session names its ids, passes its samples and ends; the runner gives its final row.
    let session = SessionId(7);
    hub.run(session);
    let history = &sinks.history;
    history
        .send(open(7, a, Method::Neg, "{}", 1_000))
        .await
        .unwrap();
    let (list, took) = piece(7, ALL, IDS, &ids);
    history.send(list).await.unwrap();
    assert!(took.await.unwrap().taken);
    let (reply, next) = oneshot::channel();
    let bodies = Report::Bodies {
        session,
        asked: None,
        compared: false,
        reply,
    };
    history.send(bodies).await.unwrap();
    assert!(matches!(next.await.unwrap(), Next::Done(_)));
    let (reply, given) = oneshot::channel();
    let samples = Report::Samples {
        session,
        window: ALL,
        saturated: Vec::new(),
        reply,
    };
    history.send(samples).await.unwrap();
    assert!(!given.await.unwrap().need.is_empty());
    history
        .send(Report::SessionEnd(neg_end(7, a, Status::Ok)))
        .await
        .unwrap();
    let Some(Toward::End { end, .. }) = toward.recv().await else {
        panic!("no end");
    };
    hub.end(session);
    history.send(Report::SessionEnd(*end)).await.unwrap();

    // Nothing takes the rows of history. A live report that goes to its chain says that the stage went on.
    for id in 100..200 {
        let report = open(id, a, Method::Live, r#"{"limit":0}"#, 1_000);
        sinks.live.send(report).await.unwrap();
    }
    while rows.queued(Lane::Live) < 100 {
        tokio::task::yield_now().await;
    }
    let waits = u64::try_from(rows.queued(Lane::Bulk)).unwrap();
    assert!((1_000..=2_002).contains(&waits), "{waits}");
    let held = account.lists(Lists::Neg);
    assert_eq!(held % (1_000 * memory::ANNOUNCED), 48, "whole parts went");
    assert!(held >= (IDS - waits) * memory::ANNOUNCED, "{held}");

    let _ = stop.send(());
    drop(sinks);
    let mut bulk = items.bulk;
    let (mut seen, mut last) = (HashSet::new(), None);
    while let Some(item) = futures_util::StreamExt::next(&mut bulk).await {
        assert!(rows.queued(Lane::Bulk) <= 2_002);
        match item {
            Item::Announced { id, relay, .. } => {
                assert_eq!((relay, last), (a, None));
                assert!(seen.insert(id.id()));
            }
            Item::Session(row, ..) if row.status != Status::Open => {
                last = Some((row.id, row.status));
            }
            _ => {}
        }
        if last.is_some() {
            break;
        }
    }
    assert_eq!(last, Some((session, Status::Ok)));
    assert_eq!(seen, ids.into_iter().collect());
    assert_eq!(account.lists(Lists::Neg), 0);
    stage.await.unwrap();
}

// Property: W moves while the channel of live is never empty: it goes by the marks of the stage, each behind the
// reports sent before it. Race: a sender that always has the next copy ready, as many relays at once have. Source of
// truth: docs/spec/collect.md#start-stop-crash (W, "the receive time up to which every live row was sent").
#[tokio::test]
async fn w_moves_under_a_steady_feed() {
    let db = TempDb::new().await;
    let a = relay(&db, "wss://a.example").await;
    let mut run = Run::start(&db, 8, None, Vec::new()).await;
    let events = synthetic(2);
    run.send(open(2, a, Method::Live, r#"{"limit":0}"#, clock::now_ms()))
        .await;
    let actor = run.actor.clone();
    let steady = events[0].clone();
    let feed = tokio::spawn(async move {
        while actor
            .send(copy(&steady, a, 2, Method::Live, clock::now_ms()))
            .await
            .is_ok()
        {}
    });
    // The channel is full from here on.
    let recv_ms = clock::now_ms();
    run.send(copy(&events[1], a, 2, Method::Live, recv_ms))
        .await;
    covered(&mut run, &db, &events[1], recv_ms).await;
    assert!(!feed.is_finished());
    feed.abort();
}

// Property: each row reaches the chain with the stream of its session: a live session and the recovery of its gap with
// `Live`, a walk of the runner with `History`, though the rows of a recovery and of a walk are both `req`. Source of
// truth: docs/spec/flow.md#live-first; the sessions that this test names to the runner.
#[tokio::test]
async fn rows_carry_the_stream_of_their_session() {
    let (items, mut chain) = testkit::rows();
    let (hub, _toward, _checks) = Hub::new();
    let a = RelayId(1);
    let admission = Admission {
        hub: Some(hub.clone()),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    hub.run(SessionId(3));
    let sessions = [(1, Method::Live), (2, Method::Req), (3, Method::Req)];
    for (id, method) in sessions {
        assert!(s.take(open(id, a, method, "{}", 1_000)).await.is_ok());
    }
    drop(s);
    let mut streams = Vec::new();
    while let Some(item) = chain.recv().await {
        if let Item::Session(row, stream, _) = item {
            streams.push((row.id.0, stream));
        }
    }
    let want = [(1, Stream::Live), (2, Stream::Live), (3, Stream::History)];
    assert_eq!(streams, want);
}

// Property: while a known read of history never answers, the recoveries of other relays, which hold bytes of the live
// pool, are written and give them back: a live socket gets room for its next copy. Race: the recoveries fill the pool
// while the read runs, as after a cut of the network. Source of truth: docs/spec/flow.md#live-first; the pool of this
// test, with room for the recoveries alone.
#[tokio::test]
async fn recovery_never_holds_the_live_pool() {
    let db = TempDb::new().await;
    let (a, b) = (
        relay(&db, "wss://a.example").await,
        relay(&db, "wss://b.example").await,
    );
    let gate = Arc::new(Semaphore::new(0));
    let mut run = Run::start(&db, 8, Some(Arc::clone(&gate)), Vec::new()).await;
    let now = clock::now_ms();
    let events = synthetic(6);
    let (old, gap) = events.split_first().unwrap();
    let pool = Pool::new(5, 5, 5);
    pool.credit().set(5);
    run.history
        .send(open(3, a, Method::Req, "{}", now))
        .await
        .unwrap();
    let permit = pool.try_take(PoolKind::History, 1).unwrap();
    let walked = copy_with(old, a, 3, Method::Req, now, permit);
    run.history.send(walked).await.unwrap();
    let metrics = run.metrics.clone();
    let asked = async || {
        while metrics.known_queue.get() != 1 {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(DEADLINE, asked()).await.unwrap();
    run.send(open(2, b, Method::Req, "{}", now)).await;
    for e in gap {
        let permit = pool.try_take(PoolKind::Live, 1).unwrap();
        run.send(copy_with(e, b, 2, Method::Req, now, permit)).await;
    }
    run.until("the recovery written", async || {
        count(&db, "SELECT uniqExact(id) FROM events").await == 5
    })
    .await;
    // The bodies can be read before the epoch has all its tables: the bytes come back with its end.
    run.until("the bytes given back", async || {
        pool.in_use(PoolKind::Live) == 0
    })
    .await;
    gate.add_permits(Semaphore::MAX_PERMITS);
}
