//! The two halves of the dedupe map and the known read in the stage (docs/spec/collect.md#dedupe-map).

use bigbrotr_core::clock;
use bigbrotr_store::ops::prune::{self, History, Month};
use bigbrotr_store::writer::UnsureBodies;

use super::*;

fn known_in(map: &SharedMap, e: &Event) -> bool {
    matches!(read_map(map).lookup(&e.id), Seen::Known { .. })
}

/// `e` enters the map as an id whose body the record holds.
fn stored(map: &SharedMap, e: &Event) {
    let Report::Copy { copy: c, .. } = copy(e, RelayId(9), 1, Method::Req, 0) else {
        panic!("no copy");
    };
    write_map(map).stored(&c);
}

/// The bodies with their number of rows, then the sightings, of what two rounds of three relays leave in a new
/// database, with a map of `bytes`; and the known reads that the stage took. Each round ends when its rows are
/// acknowledged, so the map may turn between two rounds.
async fn record_with(bytes: u64, events: &[Event]) -> (Vec<String>, usize) {
    let db = TempDb::new().await;
    for table in ["events", "sightings"] {
        let stop = format!("SYSTEM STOP MERGES {table}");
        db.clickhouse().query(&stop).execute().await.unwrap();
    }
    let mut run = Run::start(&db, 8, None, Vec::new()).await;
    *write_map(&run.map) = Recent::new(bytes);
    let now = clock::now_ms();
    let mut relays = Vec::new();
    for name in ["a", "b", "c"] {
        relays.push(relay(&db, &format!("wss://{name}.example")).await);
    }
    // The three relays give the events in turn, each one its own way: as live, as history, and every second one twice.
    let mut session = 0;
    for (round, r) in relays.iter().chain(&relays).enumerate() {
        session += 1;
        let method = if round % 3 == 0 {
            Method::Live
        } else {
            Method::Req
        };
        run.send(open(session, *r, method, "{}", now)).await;
        for part in events.chunks(10) {
            for e in part.iter().chain(part.iter().step_by(2)) {
                run.send(copy(e, *r, session, method, now)).await;
            }
            let last = part.last().unwrap();
            let row = format!(
                "SELECT count() FROM sightings WHERE relay = {} AND method = '{}' AND id = unhex('{}')",
                r.0,
                if round % 3 == 0 { "live" } else { "req" },
                hex::encode(last.id.0)
            );
            run.until("the rows of the part", || async {
                count(&db, &row).await > 0
            })
            .await;
        }
        run.send(end_with(
            session,
            *r,
            method,
            (now, now + 1),
            0,
            BTreeMap::new(),
        ))
        .await;
    }
    let (stage, chain, _) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();
    let mut rows: Vec<String> = db
        .clickhouse()
        .query("SELECT concat(hex(id), ' rows ', toString(count())) FROM events GROUP BY id ORDER BY id")
        .fetch_all()
        .await
        .unwrap();
    // The registry gives the three relays the same ids in each database.
    let sightings = "SELECT concat(hex(id), ' ', toString(relay), ' ', toString(method)) FROM sightings \
                     GROUP BY id, relay, method ORDER BY id, relay, method";
    let sightings = db.clickhouse().query(sightings).fetch_all::<String>();
    rows.extend(sightings.await.unwrap());
    let reads: Vec<u64> = db
        .query_log(
            "SELECT query_duration_ms FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND endsWith(user, '_collect') \
             AND query LIKE 'SELECT created_at, id, any(kind) AS kind FROM sightings%'",
            1,
        )
        .await;
    (rows, reads.len())
}

// dedupe::evicted_id_changes_no_record. Property: the rows of the record are the same with a map of ten ids and with one
// of a million, for the same copies of three relays, live and history, some twice: an id that left the map costs a
// read, never a second body or a lost sighting. Source of truth: docs/spec/collect.md#dedupe-map ("The two halves"); the
// rows of both databases with merges stopped, and each event with one body row. Restricted: the reads run as the user
// `collect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evicted_id_changes_no_record() {
    let events = synthetic(40);
    let (small, large) = tokio::join!(
        record_with(10 * 64, &events),
        record_with((1 << 20) * 64, &events)
    );
    assert_eq!(small.0, large.0);
    let bodies = events
        .iter()
        .map(|e| format!("{} rows 1", hex::encode_upper(e.id.0)));
    let mut bodies: Vec<String> = bodies.collect();
    bodies.sort();
    assert_eq!(small.0[..40], bodies);
    assert!(small.1 > large.1, "the small map lost ids: {small:?}");
}

// dedupe::open_epoch_id_stays, in the stage. Property: while the row of an id waits in the chain of its lane, the id
// stays in the map however many ids come after it, so a second copy is only a sighting. An acknowledgement whose W is
// not above the last W sent before the copy does not free it: that epoch was sealed before the chain took the copy. Nor
// does one of the other lane, whose chain never had the copy, nor one while the relay of the copy has a cold row
// received at or before the copy (its `pinned`). The first acknowledgement of its lane past all three does, and a cold
// row of the relay received after the copy, or of another relay, does not hold it. Source of truth: the order of the
// channel of the chain (a W goes after the rows that it covers, docs/spec/flow.md#epoch), the `pinned` rule of
// docs/spec/flow.md#cold-wait, and docs/spec/collect.md#dedupe-map ("The two halves"). Race: the acknowledgement of the
// epoch that was in flight when the copy came. Hostile: a cold row received in the same millisecond as the copy.
#[tokio::test]
async fn open_epoch_id_stays() {
    let (a, b) = (RelayId(1), RelayId(2));
    for (lane, other, method) in [
        (Lane::Live, Lane::Bulk, Method::Live),
        (Lane::Bulk, Lane::Live, Method::Req),
    ] {
        let (items, mut chain) = testkit::rows();
        let cold_tx = Lanes::each(|_| watch::Sender::new(ColdBytes::default()));
        let map: SharedMap = Arc::new(RwLock::new(Recent::new(2 * 64)));
        let admission = Admission {
            cold: Lanes::each(|lane| cold_tx.of(lane).subscribe()),
            map: Arc::clone(&map),
            ..bare()
        };
        let mut s = Stage::new(items, admission);
        let events = synthetic(8);
        for (n, relay) in [(3, a), (4, b)] {
            let opened = s.take(open(n, relay, method, "{}", 500)).await;
            assert!(opened.is_ok());
        }
        // Ids whose bodies are stored fill the young half before each acknowledgement, so it turns as soon as it may.
        let mut others = events[1..].iter();
        let mut turned = |s: &mut Stage, lane: Lane, w_ms: i64| {
            stored(&map, others.next().unwrap());
            s.confirm(lane, w_ms);
            known_in(&map, &events[0])
        };

        s.advance(1_000).await.ok().unwrap();
        let first = copy(&events[0], a, 3, method, 1_500);
        s.take(first).await.ok().unwrap();
        if lane == Lane::Bulk {
            assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
            s.answered(Default::default()).await.ok().unwrap();
        }
        assert!(turned(&mut s, lane, 1_000), "the id goes to the old half");
        assert!(turned(&mut s, lane, 1_000), "sealed before the copy came");
        let second = copy(&events[0], b, 4, method, 1_600);
        s.take(second).await.ok().unwrap();
        s.advance(2_000).await.ok().unwrap();
        assert!(turned(&mut s, other, 2_000), "an epoch of the other lane");
        cold_tx.of(lane).send_modify(|c| {
            c.pinned.insert(a, 1_500);
        });
        assert!(
            turned(&mut s, lane, 2_000),
            "the copy waits in a cold buffer"
        );
        cold_tx.of(lane).send_modify(|c| {
            c.pinned.insert(a, 1_501);
            c.pinned.insert(b, 1_000);
        });
        assert!(turned(&mut s, lane, 2_000), "the second copy took it along");
        assert!(!turned(&mut s, lane, 2_000), "the row is written");
        let mut seen = Vec::new();
        while let Some(item) = chain.try_recv() {
            if let Item::Copy(c, how, _) = item {
                seen.push((c.relay(), matches!(how, Seen::Known { .. })));
            }
        }
        assert_eq!(seen, [(a, false), (b, true)], "{lane:?}");
    }
}

// Property: each body that a chain read counts once in the verdicts, though every acknowledgement brings the totals of
// its lane since the start and the last one of a run can come twice: an epoch of history that read none is no new start
// of the totals of live. Source of truth: the totals by hand, 3 read and 1 known, then 5 and 2.
#[test]
fn verdicts_of_each_lane_count_once() {
    let (tally, metrics) = (stages::Tally::default(), AdmitMetrics::default());
    for (lane, epoch, asked, known) in [
        (Lane::Live, 1, 3, 1),
        (Lane::Bulk, 2, 0, 0),
        (Lane::Live, 3, 3, 1),
        (Lane::Bulk, 4, 0, 0),
        (Lane::Live, 5, 5, 2),
        (Lane::Live, 5, 5, 2),
        (Lane::Bulk, 4, 0, 0),
    ] {
        let ack = Ack {
            epoch,
            w_ms: 0,
            rows: 0,
            chain_ms: 0,
            copies: 0,
            unsure: UnsureBodies {
                asked,
                known,
                repeated: 0,
            },
            locators_ms: 0,
        };
        acknowledged(&tally, &metrics, 0, lane, &ack);
    }
    assert_eq!(
        (verdicts(&metrics, "known"), verdicts(&metrics, "new")),
        (2, 3)
    );
}

// Property: an id that came and was stored while a known read ran is not in the answer of that read, so the map keeps it
// until the answer: a history copy of it that waited for the read is then a sighting. The same for the read of a need
// list, whose id would else be asked again. Race: the live copy of the id comes, and its epoch is acknowledged, while
// the read runs. Source of truth: docs/spec/collect.md#dedupe-map ("The two halves"); the copies of this test.
#[tokio::test]
async fn read_in_flight_keeps_what_came() {
    let a = RelayId(1);
    let events = synthetic(8);
    let (e, others) = (&events[0], &events[1..]);
    for need in [false, true] {
        let map: SharedMap = Arc::new(RwLock::new(Recent::new(2 * 64)));
        let (items, mut chain) = testkit::rows();
        let admission = Admission {
            map: Arc::clone(&map),
            ..bare()
        };
        let mut s = Stage::new(items, admission);
        s.advance(1_000).await.ok().unwrap();
        for (n, method) in [(1, Method::Live), (2, Method::Req), (3, Method::Neg)] {
            let opened = s.take(open(n, a, method, "{}", 500)).await;
            assert!(opened.is_ok());
        }
        let (list, took) = piece(3, ALL, 1, &[e.id]);
        let mut listing = None;
        if need {
            s.take(list).await.ok().unwrap();
            listing = s.next_list();
            assert!(listing.is_some());
        } else {
            let waits = copy(e, a, 2, Method::Req, 1_100);
            s.take(waits).await.ok().unwrap();
            assert!(s.next_read(true).await.is_ok_and(|r| r.is_some()));
        }
        let live = copy(e, a, 1, Method::Live, 1_200);
        s.take(live).await.ok().unwrap();
        for (n, more) in others.iter().enumerate() {
            stored(&map, more);
            let w = 2_000 + i64::try_from(n).unwrap();
            s.advance(w).await.ok().unwrap();
            for lane in Lane::ALL {
                s.confirm(lane, w);
            }
        }
        assert!(known_in(&map, e), "need {need}");
        if let Some(read) = listing {
            let (list, found) = read.await;
            s.listed(list, found);
            assert_eq!(took.await.unwrap().wanted, 0);
        } else {
            s.answered(Default::default()).await.ok().unwrap();
        }
        let mut seen = Vec::new();
        while let Some(item) = chain.try_recv() {
            if let Item::Copy(_, how, _) = item {
                seen.push(how == Seen::Unsure);
            }
        }
        assert_eq!(seen.len(), if need { 1 } else { 2 });
        assert!(seen[0] && !seen.iter().skip(1).any(|unread| *unread));
        // The read is over: nothing holds the half.
        for more in &others[..2] {
            stored(&map, more);
            s.advance(s.w_ms + 1).await.ok().unwrap();
            for lane in Lane::ALL {
                s.confirm(lane, s.w_ms);
            }
        }
        assert!(!known_in(&map, e), "need {need}");
    }
}

// Property: the known read of a need list gets the seconds of its piece, by which the record finds the ids. Source of
// truth: the window of the list.
#[tokio::test]
async fn a_list_is_asked_with_its_piece() {
    let asked: Arc<std::sync::Mutex<Vec<_>>> = Arc::default();
    let seen = Arc::clone(&asked);
    let (items, _chain) = testkit::rows();
    let admission = Admission {
        listed: Arc::new(move |window, ids| {
            seen.lock().unwrap().push((window, ids));
            Box::pin(async { Vec::new() })
        }),
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    let opened = open(1, RelayId(1), Method::Neg, "{}", 500);
    assert!(s.take(opened).await.is_ok());
    let window = Window {
        t_from: 500,
        t_to: 900,
    };
    let id = synthetic(1)[0].id;
    assert_eq!(need_of(&mut s, 1, window, &[id]).await.wanted, 1);
    assert_eq!(*asked.lock().unwrap(), [(window, vec![id])]);
}

// Property: after a known read the next one waits for nine times as long as it took, and takes every copy that came
// since; 1,000 copies wait for no clock, and the last ones, when no more copy comes, go at once. A copy that the map
// tells by then takes none. After a read that met an engine that was away the next one waits 5 s. Source of truth:
// docs/spec/collect.md#dedupe-map ("The pace of the known read"); the clock of the test runtime, held.
#[tokio::test(start_paused = true)]
async fn few_copies_wait_for_the_next_read() {
    let relay = RelayId(1);
    let (items, _chain) = testkit::rows();
    let admission = Admission {
        queue_max: 2_000,
        ..bare()
    };
    let mut s = Stage::new(items, admission);
    let events = synthetic(1_005);
    s.take(open(2, relay, Method::Req, "{}", 1_000))
        .await
        .ok()
        .unwrap();
    let came = async |s: &mut Stage, e: &Event| {
        s.take(copy(e, relay, 2, Method::Req, 1_000))
            .await
            .ok()
            .unwrap();
    };
    let read = async |s: &mut Stage, last: bool| s.next_read(last).await.ok().unwrap().is_some();
    // Every id of the read is stored, so its copies go on by the map.
    let answer = async |s: &mut Stage| {
        let known = ids_of(&s.asked).into_iter().collect();
        s.answered((known, Vec::new())).await.ok().unwrap();
    };
    came(&mut s, &events[0]).await;
    assert!(read(&mut s, false).await);
    tokio::time::advance(Duration::from_millis(100)).await;
    s.answered(Default::default()).await.ok().unwrap();
    came(&mut s, &events[1]).await;
    assert!(s.rests() && !read(&mut s, false).await);
    tokio::time::advance(Duration::from_millis(899)).await;
    came(&mut s, &events[2]).await;
    // Entered by another copy meanwhile.
    came(&mut s, &events[0]).await;
    assert!(!read(&mut s, false).await);
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(!s.rests() && read(&mut s, false).await);
    assert_eq!(ids_of(&s.asked), [events[1].id, events[2].id]);
    tokio::time::advance(Duration::from_millis(100)).await;
    answer(&mut s).await;
    came(&mut s, &events[3]).await;
    assert!(!read(&mut s, false).await && read(&mut s, true).await);
    tokio::time::advance(Duration::from_millis(100)).await;
    answer(&mut s).await;
    let (many, last) = events[4..1_004].split_at(999);
    for e in many {
        came(&mut s, e).await;
    }
    assert!(s.rests() && !read(&mut s, false).await);
    came(&mut s, &last[0]).await;
    assert!(!s.rests() && read(&mut s, false).await);
    assert_eq!(s.asked.len(), 1_000);
    // The engine was away for ten minutes.
    tokio::time::advance(Duration::from_secs(600)).await;
    answer(&mut s).await;
    came(&mut s, &events[1_004]).await;
    tokio::time::advance(Duration::from_millis(4_999)).await;
    assert!(!read(&mut s, false).await);
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(read(&mut s, false).await);
}

// Property: a body that a refetch asked, of an id whose body is stored no more, writes nothing and gives the map no
// entry: only its row in `refetch` goes. Source of truth: docs/spec/collect.md#refetch ("An id with no stored body any more, as after
// a prune, writes nothing").
#[tokio::test]
async fn refetched_body_of_no_stored_id_writes_nothing() {
    let map: SharedMap = Arc::default();
    let (mut s, mut chain, hub, _toward) = hub_stage(&map);
    hub.refetch(SessionId(3));
    let pruned = &synthetic(1)[0];
    let body = copy(pruned, RelayId(1), 3, Method::Req, clock::now_ms());
    s.take(body).await.ok().unwrap();
    assert!(s.next_read(false).await.ok().unwrap().is_some());
    assert_eq!(ids_of(&s.asked), [pruned.id]);
    s.answered(Default::default()).await.ok().unwrap();
    assert!(!known_in(&map, pruned));
    assert_eq!(hub.take_stored(), [pruned.id]);
    while let Some(item) = chain.try_recv() {
        assert!(!matches!(item, Item::Copy(..) | Item::Raised(..)));
    }
}

// Property: `prune --provenance` beside a collect that runs, which it does not pause, makes no stored body new: the reads
// that the role took at its start know it after the prune as before. Race: the prune comes between two known reads.
// Source of truth: docs/spec/collect.md#loose-months; the sightings and the bodies, read with SQL.
#[tokio::test]
async fn provenance_pruned_beside_a_running_role() {
    let db = TempDb::with_views().await;
    let mut run = Run::start(&db, 8, None, Vec::new()).await;
    let r = relay(&db, "wss://a.example").await;
    let e = &synthetic(1)[0];
    let now = clock::now_ms();
    run.send(open(1, r, Method::Req, "{}", now)).await;
    run.send(copy(e, r, 1, Method::Req, now)).await;
    let sightings = "SELECT count() FROM sightings";
    run.until("the body", || async { count(&db, sightings).await > 0 })
        .await;
    let (stage, chain, _) = run.stop();
    stage.await.unwrap();
    chain.await.unwrap().unwrap();

    let (read, _) = reads_at_start(db.store_as("collect").await);
    let known = HashSet::from([e.id]);
    assert_eq!(read(vec![Key::of(e)], Vec::new()).await.0, known);
    let action = prune::Action::Provenance {
        month: Month::parse("2026-01").unwrap(),
        since: History::LiveOnly,
        sightings: Some(true),
    };
    let done = prune::apply(db.store(), action, Some("2026-01"), false).await;
    assert!(done.unwrap().rows > 0);
    assert_eq!(count(&db, sightings).await, 0);
    let bodies = "SELECT count() FROM events";
    assert_eq!(count(&db, bodies).await, 1);
    assert_eq!(read(vec![Key::of(e)], Vec::new()).await.0, known);
}
