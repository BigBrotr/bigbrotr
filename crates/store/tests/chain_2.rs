//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::collections::HashSet;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Access, Event, RelayId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Ack, Change, CursorMove, Epoch, SessionMethod, SessionRow, Stream};

use chain_common::*;

mod chain {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use bigbrotr_core::EventId;
    use bigbrotr_store::chain::{COLD_QUOTA_MAX, Item};
    use bigbrotr_store::dedupe::Map;
    use bigbrotr_store::pg::rows::wanted;
    use bigbrotr_store::writer::{Cold, ColdBytes, Hot, Writer};
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    use super::*;

    /// The events that the random epochs take their copies from: large enough that most epochs bring new bodies,
    /// and later ones also known ids.
    const POOL: usize = 2_000;

    #[derive(Clone, Debug)]
    struct Case {
        /// Indexes into the pool; an event of an earlier acknowledged epoch may come as a known id.
        events: Vec<usize>,
        copies: usize,
        known: Vec<bool>,
        /// The step whose right is revoked for the first commit; `None`: no failure.
        fault: Option<usize>,
        new_relay: bool,
    }

    struct State {
        writer: Writer,
        relays: Vec<RelayId>,
        /// The ids whose body an acknowledged epoch wrote.
        stored: HashSet<EventId>,
        number: u64,
    }

    fn case() -> impl Strategy<Value = Case> {
        (
            prop::collection::vec(0..POOL, 1..20),
            1..4usize,
            prop::collection::vec(any::<bool>(), 20),
            prop::option::weighted(0.9, 0..STEPS.len()),
            any::<bool>(),
        )
            .prop_map(|(events, copies, known, fault, new_relay)| Case {
                events,
                copies,
                known,
                fault,
                new_relay,
            })
    }

    // Property: after every step of 200 random epochs, each with a failure injected at a random step or none,
    // no sighting is without its body; a known id brings only its sighting. Source of truth: the anti-join of
    // data.md#write-chain, run by ClickHouse after each failed and each acknowledged commit.
    #[test]
    fn no_sighting_before_its_body() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = synthetic(POOL);
        let db = rt.block_on(TempDb::without_fsync());
        let state = RefCell::new(State {
            writer: rt.block_on(db.writer()),
            relays: rt.block_on(relays(&db, 3)),
            stored: HashSet::new(),
            number: 0,
        });
        // 200 epochs in the gate (code.md#integration-with-real-engines); PROPTEST_CASES, which
        // Config::default reads, sets a longer run.
        let cases = std::env::var_os("PROPTEST_CASES").map_or(200, |_| Config::default().cases);
        let mut runner = TestRunner::new(Config {
            cases,
            ..Config::default()
        });
        runner
            .run(&case(), |c| {
                rt.block_on(one_epoch(&db, &pool, &mut state.borrow_mut(), &c));
                Ok(())
            })
            .unwrap();
        assert_eq!(
            state.borrow().number,
            u64::from(cases),
            "every case ran one epoch"
        );
    }

    async fn one_epoch(db: &TempDb, pool: &[Event], s: &mut State, c: &Case) {
        s.number += 1;
        // A relay new to the writer, so that a failure of the relays step has a copy to refuse.
        let fresh = c.new_relay || c.fault == Some(0);
        if fresh {
            let url = canonical(&format!("wss://r{}.example.com", s.relays.len())).unwrap();
            s.relays
                .push(db.store().relay_id(&url, "operator").await.unwrap());
        }
        let mut epoch = testkit::epoch(s.number);
        let mut bodies = Vec::new();
        for (j, &i) in c.events.iter().enumerate() {
            let e = &pool[i];
            for k in 0..c.copies {
                let r = if fresh && k == 0 {
                    s.relays[s.relays.len() - 1]
                } else {
                    s.relays[(i + k) % s.relays.len()]
                };
                let a = copy(e, r, i64::try_from(s.number).unwrap());
                let seen = if s.stored.contains(&e.id) && c.known[j] {
                    Seen::Known {
                        sig8: Some(a.fingerprint()),
                    }
                } else {
                    bodies.push(e.id);
                    Seen::New
                };
                epoch.push(a, seen);
            }
        }
        epoch.push_session(session(s.number, s.relays[0], 0, 1, Status::Ok));
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        if let Some(f) = c.fault {
            refuse(db, STEPS[f]).await;
            let failed = s.writer.commit(&epoch).await;
            assert_eq!(sightings_without_event(db).await, 0, "{c:?}: {failed:?}");
            allow(db, STEPS[f]).await;
        }
        s.writer.commit(&epoch).await.unwrap();
        assert_eq!(sightings_without_event(db).await, 0, "{c:?}");
        s.stored.extend(bodies);
    }

    // Property: after an unclean stop, the open sessions close at the W that `Store::w_ms` gives, also when the
    // newest batch row is the first epoch after a restart, sealed with W 0 before any watermark. Source of truth:
    // the watermark the test sends, and docs/spec/collect.md#start-stop-crash ("open sessions close at W").
    #[tokio::test]
    async fn close_open_sessions_closes_at_w() {
        use bigbrotr_store::chain::{Item, run};
        const START: i64 = 1_796_860_000_000;
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let live = SessionRow {
            method: SessionMethod::Live,
            started_ms: START,
            ..session(1, relay, 0, 0, Status::Open)
        };
        let runs = [
            vec![
                Item::Session(live, Change::Keep),
                Item::Watermark(START + 500),
            ],
            // The restart: no watermark before the seal of its first epoch.
            Vec::new(),
        ];
        for (items, w) in runs.into_iter().zip([START + 500, 0]) {
            let (tx, rx) = tokio::sync::mpsc::channel(16);
            let (acks, mut ack) = tokio::sync::watch::channel(None);
            let chain = tokio::spawn(run(rx, db.writer().await, acks));
            for item in items {
                tx.send(item).await.unwrap();
            }
            ack.changed().await.unwrap();
            assert_eq!(ack.borrow().unwrap().w_ms, w);
            // The unclean stop: the chain ends with the session still open.
            chain.abort();
            let _ = chain.await;
        }
        assert_eq!(
            pg_count(
                &db,
                "SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch ORDER BY epoch DESC LIMIT 1"
            )
            .await,
            0
        );
        let w = db.store().w_ms().await.unwrap();
        assert_eq!(w, Some(START + 500));
        assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
        let ended: Vec<(String, i64)> = db
            .clickhouse()
            .query("SELECT toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(ended, [("interrupted".to_owned(), w.unwrap())]);
    }

    /// The events that the epochs of `announced_needs_known_id` take their copies and announcements from: small
    /// enough that most announcements cite an id of an earlier epoch.
    const ANNOUNCE_POOL: usize = 300;

    #[derive(Clone, Debug)]
    struct Announce {
        /// `(event, relay)`: a copy that `relay` served.
        copies: Vec<(usize, usize)>,
        /// `(event, relay, auth)`: an id that `relay` announced in a NIP-77 set.
        announced: Vec<(usize, usize, bool)>,
        fault: Option<usize>,
    }

    fn announce() -> impl Strategy<Value = Announce> {
        (
            prop::collection::vec((0..ANNOUNCE_POOL, 0..3usize), 0..12),
            prop::collection::vec((0..ANNOUNCE_POOL, 0..3usize, any::<bool>()), 0..12),
            prop::option::weighted(0.9, 0..STEPS.len()),
        )
            .prop_map(|(copies, announced, fault)| Announce {
                copies,
                announced,
                fault,
            })
    }

    /// What the record must hold after the epochs of `announced_needs_known_id`.
    #[derive(Default)]
    struct Model {
        /// `(id, relay, method)` of every announcement written through a `KnownId`.
        neg: HashSet<(String, u32, String)>,
        /// The announcements of ids that the map did not know: no row.
        unknown: usize,
        number: u64,
    }

    // Property: a `neg` sighting is written only through a `KnownId` that the dedupe map gave: the `neg` and
    // `neg_auth` rows of the record are exactly the announcements of ids the map knew, by the access of the session,
    // and an id the map did not know leaves no row. Over 200 random epochs with a failure at a random step or none,
    // each retried, `sightings_without_event` stays 0 after every failed and every acknowledged commit, also when an
    // id is announced in the epoch that brings its body. Source of truth: the anti-join of data.md#write-chain run by
    // ClickHouse, and the announcements the test made.
    #[test]
    fn announced_needs_known_id() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = synthetic(ANNOUNCE_POOL);
        let db = rt.block_on(TempDb::without_fsync());
        let relays = rt.block_on(relays(&db, 3));
        let writer = RefCell::new(rt.block_on(db.writer()));
        let map = RefCell::new(Map::new());
        let model = RefCell::new(Model::default());
        let cases = std::env::var_os("PROPTEST_CASES").map_or(200, |_| Config::default().cases);
        let mut runner = TestRunner::new(Config {
            cases,
            ..Config::default()
        });
        runner
            .run(&announce(), |c| {
                let (mut w, mut map, mut m) =
                    (writer.borrow_mut(), map.borrow_mut(), model.borrow_mut());
                m.number += 1;
                let n = m.number;
                let mut epoch = testkit::epoch(n);
                for &(i, r) in &c.copies {
                    let a = copy(&pool[i], relays[r], 1_796_860_000_000);
                    let seen = map.enter(&a, n);
                    epoch.push(a, seen);
                }
                for &(i, r, auth) in &c.announced {
                    let Some(id) = map.known_id(&pool[i].id) else {
                        m.unknown += 1;
                        continue;
                    };
                    let (access, method) = if auth {
                        (Access::Auth, "neg_auth")
                    } else {
                        (Access::Anon, "neg")
                    };
                    epoch.push_announced(id, relays[r], access, 1_796_860_000_000);
                    m.neg.insert((
                        hex::encode_upper(pool[i].id.0),
                        relays[r].0,
                        method.to_owned(),
                    ));
                }
                testkit::seal(&mut epoch, SEAL_MS, W_MS);
                rt.block_on(async {
                    if let Some(f) = c.fault {
                        refuse(&db, STEPS[f]).await;
                        let failed = w.commit(&epoch).await;
                        assert_eq!(sightings_without_event(&db).await, 0, "{c:?}: {failed:?}");
                        allow(&db, STEPS[f]).await;
                    }
                    w.commit(&epoch).await.unwrap();
                    assert_eq!(sightings_without_event(&db).await, 0, "{c:?}");
                });
                map.confirm(n);
                Ok(())
            })
            .unwrap();
        let m = model.borrow();
        assert_eq!(m.number, u64::from(cases), "every case ran one epoch");
        assert!(m.unknown > 0 && !m.neg.is_empty(), "both paths ran");
        let rows: HashSet<(String, u32, String)> = rt
            .block_on(
                db.clickhouse()
                    .query(
                        "SELECT hex(id), relay, toString(method) FROM sightings FINAL \
                         WHERE method IN ('neg', 'neg_auth')",
                    )
                    .fetch_all::<(String, u32, String)>(),
            )
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(rows, m.neg);
    }

    /// The `batch` rows, the cursors `(relay, stream, pos, pinned)` and the `wanted` keys `(id, relay)` of `db`.
    type Coordination = (
        i64,
        Vec<(i32, String, Option<i64>, Option<i64>)>,
        Vec<(Vec<u8>, i32)>,
    );

    async fn coordination(db: &TempDb) -> Coordination {
        let pg = db.postgres();
        let batch = pg_count(db, "SELECT count(*) FROM batch").await;
        let cursors = pg
            .query(
                "SELECT relay, stream, pos, pinned FROM cursor ORDER BY relay, stream",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
        let wanted = pg
            .query("SELECT id, relay FROM wanted ORDER BY id, relay", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        (batch, cursors, wanted)
    }

    fn live(relay: RelayId, pinned: Change, wanted: Vec<EventId>) -> CursorMove {
        CursorMove {
            relay,
            stream: Stream::Live,
            pos: Change::Keep,
            pinned,
            wanted,
        }
    }

    // Property: an epoch with one history `pos`, one `pinned` set, one `pinned` cleared and 3 `wanted` keys commits
    // all of them with its `batch` row, and deletes only the `(id, relay)` keys it lists. A backend killed with
    // `pg_terminate_backend` inside the transaction, while it waits at its cursor writes or at its `wanted` delete,
    // leaves none of them, and the retry commits all. The same epoch sent again after its acknowledgement, and an
    // epoch whose COMMIT answer was lost, write nothing a second time: a `wanted` key announced again after them stays.
    // Source of truth: the `batch`, `cursor` and `wanted` rows read by SQL, against the values the test moved.
    #[tokio::test]
    async fn cursor_moves_in_one_transaction() {
        for held in ["cursor", "wanted"] {
            let db = TempDb::without_fsync().await;
            let r = relays(&db, 3).await;
            let key = |r: RelayId| i32::try_from(r.0).unwrap();
            let ids: Vec<EventId> = synthetic(4).iter().map(|e| e.id).collect();
            let mut w = db.writer().await;
            let mut first = testkit::epoch(1);
            first.push_cursor(live(r[2], Change::Set(1_000), Vec::new()));
            testkit::seal(&mut first, SEAL_MS, W_MS);
            w.commit(&first).await.unwrap();
            let at = std::time::SystemTime::UNIX_EPOCH;
            for (relay, wanted) in [
                (r[0], vec![ids[0].0, ids[1].0, ids[3].0]),
                (r[1], vec![ids[0].0, ids[2].0]),
            ] {
                wanted::insert(db.postgres(), key(relay), at, &wanted)
                    .await
                    .unwrap();
            }
            let before = coordination(&db).await;

            let mut second = testkit::epoch(2);
            second.push_cursor(CursorMove {
                wanted: vec![ids[0], ids[1]],
                ..history(r[0], 1_700_000_000)
            });
            second.push_cursor(live(r[1], Change::Set(2_000), vec![ids[2]]));
            // A second move of the same cursor that changes nothing keeps the first.
            second.push_cursor(live(r[1], Change::Keep, vec![ids[2]]));
            second.push_cursor(live(r[2], Change::Clear, Vec::new()));
            testkit::seal(&mut second, SEAL_MS, W_MS);

            db.postgres()
                .batch_execute(&format!("BEGIN; LOCK TABLE {held} IN EXCLUSIVE MODE"))
                .await
                .unwrap();
            let mut killed = false;
            let result = {
                let commit = w.commit(&second);
                tokio::pin!(commit);
                loop {
                    tokio::select! {
                        r = &mut commit => break r,
                        pid = waiting(&db), if !killed => {
                            db.postgres().execute("SELECT pg_terminate_backend($1)", &[&pid]).await.unwrap();
                            killed = true;
                        }
                    }
                }
            };
            db.postgres().batch_execute("ROLLBACK").await.unwrap();
            assert!(killed && result.is_err(), "{held}: {result:?}");
            assert_eq!(coordination(&db).await, before, "{held}");

            w.commit(&second).await.unwrap();
            let moved = (
                2,
                vec![
                    (key(r[0]), "history".to_owned(), Some(1_700_000_000), None),
                    (key(r[1]), "live".to_owned(), None, Some(2_000)),
                    (key(r[2]), "live".to_owned(), None, None),
                ],
                vec![
                    (ids[0].0.to_vec(), key(r[1])),
                    (ids[3].0.to_vec(), key(r[0])),
                ],
            );
            let mut want = moved.clone();
            want.2.sort();
            assert_eq!(coordination(&db).await, want, "{held}");

            // Sent again after its acknowledgement: a key announced again in between stays.
            wanted::insert(db.postgres(), key(r[0]), at, &[ids[0].0])
                .await
                .unwrap();
            want.2.push((ids[0].0.to_vec(), key(r[0])));
            want.2.sort();
            w.commit(&second).await.unwrap();
            assert_eq!(coordination(&db).await, want, "{held}: sent twice");

            // A lost COMMIT answer: the transaction committed while the writer stopped waiting for it.
            let mut third = testkit::epoch(3);
            third.push_cursor(live(r[1], Change::Clear, Vec::new()));
            third.push_cursor(CursorMove {
                wanted: vec![ids[3]],
                ..history(r[0], 1_690_000_000)
            });
            testkit::seal(&mut third, SEAL_MS, W_MS);
            db.postgres()
                .batch_execute(
                    "CREATE FUNCTION hold_commit() RETURNS trigger LANGUAGE plpgsql AS \
                     $$BEGIN PERFORM pg_advisory_xact_lock(7); RETURN NULL; END$$; \
                     CREATE CONSTRAINT TRIGGER hold_commit AFTER INSERT ON batch DEFERRABLE INITIALLY DEFERRED \
                     FOR EACH ROW EXECUTE FUNCTION hold_commit(); \
                     SELECT pg_advisory_lock(7)",
                )
                .await
                .unwrap();
            tokio::select! {
                r = w.commit(&third) => panic!("COMMIT answered while held: {r:?}"),
                _ = waiting(&db) => {}
            }
            db.postgres()
                .batch_execute("SELECT pg_advisory_unlock(7)")
                .await
                .unwrap();
            // The id is announced again once the held transaction deleted its row.
            wanted::insert(db.postgres(), key(r[0]), at, &[ids[3].0])
                .await
                .unwrap();
            assert_eq!(w.commit(&third).await.unwrap().epoch, 3);
            want.0 = 3;
            want.1[0].2 = Some(1_690_000_000);
            want.1[1].3 = None;
            assert_eq!(coordination(&db).await, want, "{held}: lost answer");
        }
    }

    // Property: the moves of one cursor in one epoch merge per column, and a `pos` clear writes NULL. A live `pos`
    // change (a set or a clear) and a `pinned` clear of one relay commit both, in either order; a move that changes
    // only `pinned` keeps `pos`; of two changes of one column the later one is written, also a set after a clear; a
    // clear of a relay with no cursor row writes a row with no position. Then doctor finds no cursor beyond the
    // acknowledged data. Source of truth: the `cursor` rows read by SQL, against the values the test moved
    // (docs/spec/flow.md#epoch, step 5: "a `pos` change and a `pinned` change of one cursor in one epoch both commit; of
    // two changes of one column, the later one is written"); the invariants of `bigbrotr doctor` (lane store-ops).
    #[tokio::test]
    async fn cursor_move_to_null() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 7).await;
        let key = |r: RelayId| i32::try_from(r.0).unwrap();
        let mut w = db.writer().await;
        let at = |relay, pos, pinned| CursorMove {
            pos,
            ..live(relay, pinned, Vec::new())
        };
        let mut first = testkit::epoch(1);
        for &relay in &r[..6] {
            first.push_cursor(at(relay, Change::Set(1_000), Change::Set(500)));
        }
        testkit::seal(&mut first, SEAL_MS, W_MS);
        w.commit(&first).await.unwrap();

        let mut second = testkit::epoch(2);
        // A `pos` clear, then a `pinned` clear; and the other order.
        second.push_cursor(at(r[0], Change::Clear, Change::Keep));
        second.push_cursor(at(r[0], Change::Keep, Change::Clear));
        second.push_cursor(at(r[1], Change::Keep, Change::Clear));
        second.push_cursor(at(r[1], Change::Clear, Change::Keep));
        // A `pos` set, then a `pinned` clear; and the other order.
        second.push_cursor(at(r[2], Change::Set(2_000), Change::Keep));
        second.push_cursor(at(r[2], Change::Keep, Change::Clear));
        second.push_cursor(at(r[3], Change::Keep, Change::Clear));
        second.push_cursor(at(r[3], Change::Set(2_000), Change::Keep));
        // Only `pinned` moves.
        second.push_cursor(at(r[4], Change::Keep, Change::Set(800)));
        // A clear, then a set of `pos`.
        second.push_cursor(at(r[5], Change::Clear, Change::Keep));
        second.push_cursor(at(r[5], Change::Set(3_000), Change::Keep));
        // No row yet.
        second.push_cursor(at(r[6], Change::Clear, Change::Keep));
        testkit::seal(&mut second, SEAL_MS, W_MS);
        w.commit(&second).await.unwrap();

        let (_, cursors, _) = coordination(&db).await;
        let row = |relay, pos, pinned| (key(relay), "live".to_owned(), pos, pinned);
        assert_eq!(
            cursors,
            vec![
                row(r[0], None, None),
                row(r[1], None, None),
                row(r[2], Some(2_000), None),
                row(r[3], Some(2_000), None),
                row(r[4], Some(1_000), Some(800)),
                row(r[5], Some(3_000), Some(500)),
                row(r[6], None, None),
            ]
        );
        let invariants = invariants(&db).await;
        assert!(
            invariants.contains(&("cursors_beyond_acknowledged", 0)),
            "{invariants:?}"
        );
    }

    /// The quota of one relay (docs/spec/flow.md#path, step 6).
    const RELAY_QUOTA: u64 = 32_000_000;

    /// Every partition of `events` and `sightings`: the two overflow partitions, then each month of 2020 to 2039
    /// (docs/spec/data.md#partitions).
    fn all_months() -> Vec<u32> {
        let months: Vec<u32> = [0, 1]
            .into_iter()
            .chain((2020..2040).flat_map(|y| (1..=12).map(move |m| y * 100 + m)))
            .collect();
        assert_eq!(months.len(), 242);
        months
    }

    /// The ids of the sightings of `relay` in the record.
    async fn present(db: &TempDb, relay: RelayId) -> HashSet<String> {
        db.clickhouse()
            .query("SELECT DISTINCT hex(id) FROM sightings WHERE relay = ?")
            .bind(relay.0)
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    /// The partitions of the `events` parts that are new since `seen`. With merges stopped, an INSERT of one
    /// partition makes one part.
    async fn new_parts(db: &TempDb, seen: &mut HashSet<String>) -> BTreeSet<String> {
        let parts: Vec<(String, String)> = db
            .clickhouse()
            .query(
                "SELECT name, partition_id FROM system.parts WHERE database = currentDatabase() \
                 AND table = 'events'",
            )
            .fetch_all()
            .await
            .unwrap();
        parts
            .into_iter()
            .filter(|(name, _)| seen.insert(name.clone()))
            .map(|(_, partition)| partition)
            .collect()
    }

    /// The session row and status of `id`, by SQL.
    async fn status_of(db: &TempDb, id: u64) -> (String, i64) {
        db.clickhouse()
            .query(
                "SELECT toString(status), toUnixTimestamp64Milli(ended) FROM sessions FINAL WHERE id = ?",
            )
            .bind(id)
            .fetch_one()
            .await
            .unwrap()
    }

    /// The time of `ms` on the clock of the chain.
    fn time_of(ms: i64) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
    }

    /// Holds `batch` on the test's connection until its `COMMIT`: an epoch transaction waits at its `batch` row, and a
    /// read of the table goes on.
    async fn hold_batch(db: &TempDb) {
        db.postgres()
            .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
            .await
            .unwrap();
    }

    /// The pid of a backend other than `not` that waits for the lock on `batch`: an epoch transaction that the hold
    /// stopped.
    async fn batch_waiter(db: &TempDb, not: Option<i32>) -> i32 {
        let wait = async {
            loop {
                let rows = db
                    .postgres()
                    .query(
                        "SELECT pid FROM pg_locks WHERE relation = 'batch'::regclass AND NOT granted",
                        &[],
                    )
                    .await
                    .unwrap();
                if let Some(pid) = rows.iter().map(|r| r.get(0)).find(|p| Some(*p) != not) {
                    return pid;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(600), wait)
            .await
            .unwrap_or_else(|_| panic!("no epoch transaction waits for batch in 600 s"))
    }

    async fn batch_rows(db: &TempDb, epoch: u64) -> i64 {
        pg_count(
            db,
            &format!("SELECT count(*) FROM batch WHERE epoch = {epoch}"),
        )
        .await
    }

    /// Waits for the ack of epoch `want`.
    async fn ack_of(run: &mut Run, want: u64) -> Ack {
        let ack = *run
            .acks
            .wait_for(|a| a.is_some_and(|a| a.epoch >= want))
            .await
            .unwrap();
        let ack = ack.unwrap();
        assert_eq!(ack.epoch, want);
        run.last = want;
        ack
    }

    // Property: over 50 epochs, `Writer::chain_running` is the seal time of the epoch from its take until its
    // acknowledgement, and `None` after each acknowledgement and while the chain is idle; a receiver woken at each
    // change sees exactly that sequence. The test holds `batch` in each epoch, so the chain is in flight for certain
    // while the value is read. Source of truth: the clock the test sets, the acknowledgement channel and the `batch`
    // rows read by SQL, and docs/spec/flow.md#governor ("publishes the time at which the chain took the epoch in
    // flight (none after the acknowledgement)").
    #[tokio::test]
    async fn running_follows_the_chain() {
        let db = TempDb::without_fsync().await;
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut running = run.running.take().unwrap();
        let mut woken = running.clone();
        let changes = tokio::spawn(async move {
            let mut seen = Vec::new();
            while woken.changed().await.is_ok() {
                seen.push(*woken.borrow_and_update());
            }
            seen
        });
        let mut taken = Vec::new();
        for _ in 0..50 {
            let want = run.last + 1;
            assert_eq!(*running.borrow(), None, "idle before epoch {want}");
            assert_eq!(batch_rows(&db, want).await, 0);
            hold_batch(&db).await;
            let due = run.deadline().await;
            run.clock.set(due);
            let value =
                *tokio::time::timeout(Duration::from_secs(600), running.wait_for(Option::is_some))
                    .await
                    .unwrap_or_else(|_| panic!("no take in 600 s"))
                    .unwrap();
            assert_eq!(value, Some(time_of(due)), "epoch {want}");
            batch_waiter(&db, None).await;
            assert_eq!(batch_rows(&db, want).await, 0);
            assert!(run.acks.borrow().is_none_or(|a| a.epoch < want));
            assert_eq!(*running.borrow(), Some(time_of(due)), "epoch {want}");
            db.postgres().batch_execute("COMMIT").await.unwrap();
            ack_of(&mut run, want).await;
            assert_eq!(*running.borrow(), None, "at the ack of epoch {want}");
            assert_eq!(batch_rows(&db, want).await, 1);
            taken.push(time_of(due));
        }
        // The clean stop commits one more epoch, sealed at the clock of the last one.
        taken.push(time_of(run.clock.now()));
        let last = run.last + 1;
        run.stop().await;
        assert_eq!(batch_rows(&db, last).await, 1);
        let want: Vec<_> = taken.into_iter().flat_map(|t| [Some(t), None]).collect();
        assert_eq!(changes.await.unwrap(), want);
    }

    // Property: an epoch whose transaction fails and is sent again keeps the time of its first take, also after the
    // clock passed the next deadline; a receiver made during the hold reads that time; with every receiver dropped,
    // the chain acknowledges the epoch and the next one. Source of truth: the clock the test sets, the cancel of the
    // waiting transaction by PostgreSQL (a new backend waits after it), the acknowledgement channel and the `batch`
    // rows read by SQL.
    #[tokio::test]
    async fn running_keeps_the_first_take() {
        let db = TempDb::without_fsync().await;
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let running = run.running.take().unwrap();
        hold_batch(&db).await;
        let due = run.deadline().await;
        run.clock.set(due);
        let first = batch_waiter(&db, None).await;
        assert_eq!(*running.borrow(), Some(time_of(due)));

        run.clock.set(due + 10_000);
        let cancelled: bool = db
            .postgres()
            .query_one("SELECT pg_cancel_backend($1)", &[&first])
            .await
            .unwrap()
            .get(0);
        assert!(cancelled);
        // The writer opens a new connection after a failed transaction: a second backend waits.
        batch_waiter(&db, Some(first)).await;
        assert_eq!(batch_rows(&db, run.last + 1).await, 0);
        assert_eq!(*running.borrow(), Some(time_of(due)), "sent again");
        let late = running.clone();
        assert_eq!(*late.borrow(), Some(time_of(due)), "made during the hold");

        drop((running, late));
        db.postgres().batch_execute("COMMIT").await.unwrap();
        let want = run.last + 1;
        ack_of(&mut run, want).await;
        // The clock is past the next deadline, so the next epoch goes at once.
        ack_of(&mut run, want + 1).await;
        assert_eq!(batch_rows(&db, want).await, 1);
        assert_eq!(batch_rows(&db, want + 1).await, 1);
        run.stop().await;
    }

    /// The permit of a copy of `e` from `pool`, of its received size (docs/spec/flow.md#permits, item 1), and the
    /// size.
    fn received(pool: &Pool, e: &Event) -> (Permit, u64) {
        let len = u64::try_from(e.to_json().len()).unwrap();
        (pool.try_take(PoolKind::Live, len).unwrap(), len)
    }

    // chain::copy_permits_return_at_ack. Property: the chain keeps the permit of each copy, shrunk to the bytes of its
    // rows, until the epoch that writes the rows is acknowledged: the pool stays taken while that epoch waits at its
    // `batch` row, also after a try of it that PostgreSQL cancels, and gives the bytes back with its acknowledgement. A
    // new copy keeps more than its content and less than its received size; a known copy keeps 48 B, its sighting row.
    // A copy that comes while the epoch is in flight keeps its permit until the acknowledgement of the next epoch. A
    // cold copy outside the hold moves its bytes to the cold total and gives its permit back as the chain takes it.
    // Source of truth: `Pool::in_use` of the pool of the permits, the `batch` rows by SQL, the received sizes and the
    // contents, docs/spec/flow.md#permits (item 2: "about 48 B for a known copy ... the whole row for a new body until
    // its epoch is confirmed") and docs/spec/flow.md#cold-quota. Hostile: a cancelled try of the epoch. Race: copies
    // sent while the epoch is in flight. Restricted: a known copy, which keeps only its sighting; a cold copy, which
    // keeps none.
    #[tokio::test]
    async fn copy_permits_return_at_ack() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 2).await;
        // 2026-12 is hot at the clock of the test, 2021-01 is cold.
        let starts = month_starts(&db, &[202_612, 202_101]).await;
        let base = synthetic(1).remove(0);
        let pool = Pool::new(1 << 30, 0, 0);
        let in_use = || pool.in_use(PoolKind::Live);
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut sent = 0;
        // Sends a new copy of a hot event of `relay` and returns the bytes its permit keeps.
        let mut hot = async |run: &mut Run, relay: RelayId| {
            let e = month_event(&base, starts[0], sent, 2_000);
            sent += 1;
            let before = in_use();
            let (p, len) = received(&pool, &e);
            run.send(Item::Copy(known_copy(&e, relay, RECV0), Seen::New, p))
                .await;
            run.settle().await;
            let kept = in_use() - before;
            let content = u64::try_from(e.content.len()).unwrap();
            assert!(kept > content && kept < len, "{kept} B of {len} B");
            (e, kept)
        };

        let (first, mut a) = hot(&mut run, r[0]).await;
        // Restricted: the copy of another relay, known by the map, keeps its sighting row only.
        let (p, _) = received(&pool, &first);
        run.send(Item::Copy(
            known_copy(&first, r[1], RECV0),
            Seen::Known { sig8: None },
            p,
        ))
        .await;
        run.settle().await;
        assert_eq!(in_use(), a + 48);
        a += 48;
        for _ in 0..3 {
            a += hot(&mut run, r[0]).await.1;
        }
        // Restricted: a cold copy outside the hold gives its bytes to the cold total.
        let e = month_event(&base, starts[1], 0, 2_000);
        let (p, _) = received(&pool, &e);
        run.send(Item::Copy(known_copy(&e, r[1], RECV0), Seen::New, p))
            .await;
        run.settle().await;
        assert_eq!(in_use(), a);
        let cold = run.cold.borrow().clone();
        assert!(cold.total > 2_000 && !cold.hold, "{cold:?}");

        // The epoch waits at its `batch` row: its permits stay taken.
        hold_batch(&db).await;
        let due = run.deadline().await;
        run.clock.set(due);
        let first_try = batch_waiter(&db, None).await;
        assert_eq!(in_use(), a);
        // Race: two copies while it is in flight go into the next epoch, with their permits.
        let mut b = 0;
        for _ in 0..2 {
            b += hot(&mut run, r[1]).await.1;
        }
        assert_eq!(in_use(), a + b);
        // Hostile: PostgreSQL cancels the try; the writer sends the epoch again, and the permits stay.
        let cancelled: bool = db
            .postgres()
            .query_one("SELECT pg_cancel_backend($1)", &[&first_try])
            .await
            .unwrap()
            .get(0);
        assert!(cancelled);
        batch_waiter(&db, Some(first_try)).await;
        let want = run.last + 1;
        assert_eq!(batch_rows(&db, want).await, 0);
        assert_eq!(in_use(), a + b);
        db.postgres().batch_execute("COMMIT").await.unwrap();
        ack_of(&mut run, want).await;
        assert_eq!(batch_rows(&db, want).await, 1);
        assert_eq!(in_use(), b, "the epoch acknowledged");
        run.epoch().await;
        assert_eq!(in_use(), 0, "the next epoch acknowledged");
        run.stop().await;
        assert_eq!(in_use(), 0);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM events FINAL").await,
            u64::try_from(sent + 1).unwrap()
        );
        assert_eq!(
            ch_count(&db, "SELECT count() FROM sightings FINAL").await,
            u64::try_from(sent + 2).unwrap()
        );
        assert_eq!(broken(&db).await, []);
    }

    // Property: a length sent on the governor's channel holds from the next epoch: the open epoch keeps the deadline
    // it opened with, the epoch after it ends that length after its seal, and a value under 2 s gives 2 s. An epoch
    // is not sealed before its deadline: a row sent 1 ms before it is in that epoch. Source of truth: the deadline
    // that the chain asks of its clock, the `sessions` rows read by SQL after each acknowledgement, and
    // docs/spec/flow.md#epoch ("The epoch length").
    #[tokio::test]
    async fn epoch_length_follows_governor() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let first = run.deadline().await;
        assert_eq!(first, CLOCK0 + 2_000);
        // (length sent while an epoch is open, the length of the epoch after it)
        let lengths = [
            (6_000, 6_000),
            (500, 2_000),
            (0, 2_000),
            (10_000, 10_000),
            (2_001, 2_001),
        ];
        let mut due = first;
        let mut sent = 2_000;
        for (k, (length, want)) in lengths.into_iter().enumerate() {
            run.length.send_replace(Duration::from_millis(length));
            assert_eq!(run.deadline().await, due, "the open epoch keeps its length");
            run.clock.set(due - 1);
            let id = 900 + u64::try_from(k).unwrap();
            run.send(Item::Session(
                session(id, relay, 0, 1, Status::Ok),
                Change::Keep,
            ))
            .await;
            run.epoch_at(due).await;
            assert_eq!(status_of(&db, id).await.0, "ok");
            let next = run.deadline().await;
            assert_eq!(next - due, want, "length {length} after {sent}");
            due = next;
            sent = length;
        }
        run.stop().await;
    }

    // Property: a locator insert into a table with more than 300 parts in a partition, or past its 2 s deadline
    // under a ClickHouse that delays it, is skipped: the epoch is acknowledged with its other rows, and its
    // PostgreSQL transaction marks (that table, the insert day of the epoch) in `marked_day`, since the seal. A
    // transaction that fails after the skip marks nothing; its retry marks the day once. The writer runs as the user
    // `collect`, with its grants. Source of truth: the parts the test made (one per insert block while merges stop),
    // the table settings of ClickHouse that delay an insert, and the rows read by SQL.
    #[tokio::test]
    async fn locator_skip_marks_day() {
        use bigbrotr_store::pg::rows::marked_day::{self, Locator, Mark};
        let sealed = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(SEAL_MS).unwrap());
        // 301 parts in `tags`, one per insert block.
        let db = TempDb::without_fsync().await;
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES tags").execute().await.unwrap();
        ch.query(
            "INSERT INTO tags (name, value, created_at, kind, pk4, id4, ins) \
             SELECT 'p', toString(number), number, 1, 'abcd', 'abcd', 1 FROM numbers(301) \
             SETTINGS max_block_size = 1, max_insert_block_size = 1, min_insert_block_size_rows = 1, \
             min_insert_block_size_bytes = 0",
        )
        .execute()
        .await
        .unwrap();
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = 'tags' AND active"
            )
            .await,
            301
        );
        let relay = relays(&db, 1).await;
        let epoch = walk(1, &synthetic(30), &relay, 1_000);
        let mut w = db.writer().await;
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&epoch).await.is_err());
        assert!(marked_day::list(db.postgres()).await.unwrap().is_empty());
        db.allow_insert_postgres("batch").await;
        w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM tags WHERE name = 't'").await,
            0
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM id_index").await, 30);
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 30);
        assert_eq!(
            marked_day::list(db.postgres()).await.unwrap(),
            [Mark {
                tbl: Locator::Tags,
                ins: i32::from(SEAL_DAY),
                since: sealed
            }]
        );

        // A slow ClickHouse: each insert into `tags` waits 6 s, past the deadline.
        let db = TempDb::without_fsync().await;
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES tags").execute().await.unwrap();
        for i in 0..2 {
            ch.query(&format!(
                "INSERT INTO tags (name, value, created_at, kind, pk4, id4, ins) VALUES ('p', '{i}', 1, 1, 'abcd', 'abcd', 1)"
            ))
            .execute()
            .await
            .unwrap();
        }
        ch.query(
            "ALTER TABLE tags MODIFY SETTING parts_to_delay_insert = 1, parts_to_throw_insert = 1000000, \
             max_delay_to_insert = 6, min_delay_to_insert_ms = 6000",
        )
        .execute()
        .await
        .unwrap();
        let relay = relays(&db, 1).await;
        let epoch = walk(1, &synthetic(30), &relay, 1_000);
        let ack = db.writer().await.commit(&epoch).await.unwrap();
        assert_eq!(ack.epoch, 1);
        assert_eq!(ch_count(&db, "SELECT count() FROM id_index").await, 30);
        assert_eq!(
            marked_day::list(db.postgres()).await.unwrap(),
            [Mark {
                tbl: Locator::Tags,
                ins: i32::from(SEAL_DAY),
                since: sealed
            }]
        );
    }

    // Property: one relay that serves events of 242 months (the two overflow partitions included) fills cold
    // buffers of the 240 months that are not hot: its cold bytes, published at each row, reach 32 MB at the row that
    // crosses it, so a producer that stops there holds at most 32 MB and one row; they are at least the content of its
    // cold rows. No buffer goes out before 300 s; then each epoch writes 4 cold parts, the oldest first, and the
    // relay's `pinned` after each acknowledgement is the receive time of its oldest row not in the record. A crash in
    // the middle of an epoch keeps that `pinned`, and every row missing from the record is received at or after it;
    // the open live session closes there. A restart that serves the relay again from `pinned` leaves each row once
    // and no invariant broken. Source of truth: the rows the test sent, the parts and rows read by SQL, and
    // docs/spec/flow.md#epoch ("Hot and cold months").
    #[tokio::test]
    async fn cold_quota_and_pinned() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let months = all_months();
        let hot = |m: u32| m == 202_611 || m == 202_612;
        let cold_months: Vec<String> = {
            let mut c: Vec<u32> = months.iter().copied().filter(|&m| !hot(m)).collect();
            c.sort_unstable();
            c.iter().map(u32::to_string).collect()
        };
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        run.send(Item::Session(
            SessionRow {
                method: SessionMethod::Live,
                started_ms: RECV0 - 1_000,
                ..session(1, relay, 0, 0, Status::Open)
            },
            Change::Keep,
        ))
        .await;

        // (event, receive time, month)
        let mut sent: Vec<(Event, i64, u32)> = Vec::new();
        let mut before = 0;
        loop {
            let n = sent.len();
            let e = month_event(&base, starts[n % 242], n, 16_000);
            let recv = RECV0 + i64::try_from(n).unwrap();
            run.send(Item::Copy(known_copy(&e, relay, recv), Seen::New, permit()))
                .await;
            sent.push((e, recv, months[n % 242]));
            run.settle().await;
            let now = run.cold.borrow().relays.get(&relay).copied().unwrap_or(0);
            if now >= RELAY_QUOTA {
                break;
            }
            before = now;
        }
        let c = run.cold.borrow().clone();
        assert!(before < RELAY_QUOTA, "{before}");
        let cold: Vec<&(Event, i64, u32)> = sent.iter().filter(|s| !hot(s.2)).collect();
        let content: u64 = cold
            .iter()
            .map(|s| u64::try_from(s.0.content.len()).unwrap())
            .sum();
        let rows = u64::try_from(cold.len()).unwrap();
        assert_eq!(c.total, c.relays[&relay]);
        assert!(
            c.total >= content && c.total <= content + 1_024 * rows,
            "{c:?}"
        );
        assert!(!c.hold);
        let w_ms = sent.last().unwrap().1;
        run.send(Item::Watermark(w_ms)).await;

        let check_pinned = async |db: &TempDb| {
            let present = present(db, relay).await;
            let oldest = sent
                .iter()
                .filter(|s| !present.contains(&id_hex(&s.0)))
                .map(|s| s.1)
                .min();
            assert_eq!(pinned_of(db, relay).await, oldest);
            oldest
        };
        let mut seen = HashSet::new();
        assert!(new_parts(&db, &mut seen).await.is_empty());
        // No buffer is due: the epoch writes the hot months only.
        run.epoch().await;
        let parts = new_parts(&db, &mut seen).await;
        assert!(
            parts.iter().all(|p| p == "202611" || p == "202612"),
            "{parts:?}"
        );
        assert_eq!(check_pinned(&db).await, Some(cold[0].1));
        // 300 s later every buffer is due: 4 parts per epoch, the oldest first (all came at one time: by month).
        let mut at = CLOCK0 + 300_000;
        for k in 0..10 {
            run.epoch_at(at).await;
            let parts: Vec<String> = new_parts(&db, &mut seen).await.into_iter().collect();
            assert_eq!(parts, cold_months[4 * k..4 * k + 4], "epoch {k}");
            check_pinned(&db).await.unwrap();
            at = run.deadline().await;
        }

        // The crash: the next epoch writes its ClickHouse rows, and its transaction is refused until the chain dies.
        let pinned = check_pinned(&db).await.unwrap();
        db.refuse_insert_postgres("batch").await;
        let due = run.deadline().await;
        run.clock.set(due);
        while new_parts(&db, &mut seen).await.is_empty() {}
        run.crash().await;
        db.allow_insert_postgres("batch").await;
        assert_eq!(pinned_of(&db, relay).await, Some(pinned));
        let kept = present(&db, relay).await;
        assert!(kept.len() < sent.len());
        for (e, recv, _) in &sent {
            assert!(
                kept.contains(&id_hex(e)) || *recv >= pinned,
                "row at {recv} lost below pinned {pinned}"
            );
        }
        assert!(pinned < w_ms);
        assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
        assert_eq!(status_of(&db, 1).await, ("interrupted".to_owned(), pinned));

        // The restart serves the relay again from `pinned`; the clean stop writes every cold row.
        let run = Run::start(&db, CLOCK0 + 3_600_000, COLD_QUOTA_MAX).await;
        for (e, recv, _) in sent.iter().filter(|s| s.1 >= pinned) {
            run.send(Item::Copy(known_copy(e, relay, *recv), Seen::New, permit()))
                .await;
        }
        run.send(Item::Watermark(w_ms)).await;
        run.stop().await;
        let n = u64::try_from(sent.len()).unwrap();
        assert_eq!(present(&db, relay).await.len(), sent.len());
        assert_eq!(
            ch_count(&db, "SELECT count() FROM sightings FINAL").await,
            n
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, n);
        assert_eq!(pinned_of(&db, relay).await, None);
        assert_eq!(broken(&db).await, []);
    }

    /// Fails unless the `pinned` times on `Writer::cold()` are, relay by relay, the `pinned` of the live cursor read by
    /// SQL: a relay with none has no entry. Returns them.
    async fn published_is_sql(
        db: &TempDb,
        cold: &tokio::sync::watch::Receiver<ColdBytes>,
        relays: &[RelayId],
    ) -> BTreeMap<RelayId, i64> {
        let published = cold.borrow().pinned.clone();
        let mut sql = BTreeMap::new();
        for &r in relays {
            if let Some(p) = pinned_of(db, r).await {
                sql.insert(r, p);
            }
        }
        assert_eq!(published.into_iter().collect::<BTreeMap<_, _>>(), sql);
        sql
    }

    // Property: the value on `Writer::cold()` holds, for each relay, the `pinned` time of its live cursor by SQL, at
    // every step: two relays whose rows of old months wait in cold buffers (one with an older row that came later),
    // a third with rows of a hot month only (no entry), while an epoch that sets `pinned` is in flight (the old
    // value: its transaction waits), after its acknowledgement (the receive time of the oldest cold row), after the
    // cold rows are written and acknowledged (no entry, `pinned` NULL), across a crash between the cold rows written
    // to ClickHouse and the transaction that clears `pinned` (the old value stays on both), at the open of the next
    // writer (the value that the crash left) and after its clean stop (no entry). The cold bytes of a relay show at
    // once, its `pinned` only with its acknowledged epoch. Source of truth: the `cursor` rows read by SQL, the receive
    // times the test sent, and docs/spec/data.md#postgresql (`pinned`: the oldest receive time not acknowledged of a
    // cold partition).
    #[tokio::test]
    async fn cold_publishes_pinned() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let (a, b, c) = (r[0], r[1], r[2]);
        let starts = month_starts(&db, &[202_305, 202_103, 202_612]).await;
        let base = synthetic(1).remove(0);
        let mut n = 0;
        let mut event = |start: u64| {
            n += 1;
            month_event(&base, start, n, 100)
        };
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut sent: Vec<(Event, RelayId)> = Vec::new();
        for (relay, start, recv) in [
            (a, starts[0], RECV0 + 30),
            (a, starts[0], RECV0 + 10),
            (b, starts[1], RECV0 + 20),
            (c, starts[2], RECV0 + 5),
        ] {
            let e = event(start);
            run.send(Item::Copy(known_copy(&e, relay, recv), Seen::New, permit()))
                .await;
            sent.push((e, relay));
        }
        run.settle().await;
        let bytes = run.cold.borrow().clone();
        assert_eq!(
            bytes.relays.keys().copied().collect::<BTreeSet<_>>(),
            BTreeSet::from([a, b])
        );
        assert!(published_is_sql(&db, &run.cold, &r).await.is_empty());

        // The epoch that sets `pinned` is in flight: its transaction waits for `batch`.
        hold_batch(&db).await;
        let due = run.deadline().await;
        run.clock.set(due);
        batch_waiter(&db, None).await;
        assert!(published_is_sql(&db, &run.cold, &r).await.is_empty());
        db.postgres().batch_execute("COMMIT").await.unwrap();
        let want = run.last + 1;
        ack_of(&mut run, want).await;
        assert_eq!(
            published_is_sql(&db, &run.cold, &r).await,
            BTreeMap::from([(a, RECV0 + 10), (b, RECV0 + 20)])
        );
        assert!(present(&db, c).await.contains(&id_hex(&sent[3].0)));
        assert!(present(&db, a).await.is_empty());

        // An older row of b comes later, in another cold month.
        let e = event(starts[0]);
        run.send(Item::Copy(
            known_copy(&e, b, RECV0 + 1),
            Seen::New,
            permit(),
        ))
        .await;
        sent.push((e, b));
        run.epoch().await;
        assert_eq!(
            published_is_sql(&db, &run.cold, &r).await,
            BTreeMap::from([(a, RECV0 + 10), (b, RECV0 + 1)])
        );

        // 300 s later the cold rows are written and acknowledged.
        run.epoch_at(CLOCK0 + 300_000).await;
        assert!(published_is_sql(&db, &run.cold, &r).await.is_empty());
        assert_eq!(run.cold.borrow().total, 0);
        for (e, relay) in &sent {
            assert!(present(&db, *relay).await.contains(&id_hex(e)));
        }

        // The crash: new cold rows of a set `pinned`; the epoch that writes them is refused until the chain dies.
        let e = event(starts[1]);
        run.send(Item::Copy(
            known_copy(&e, a, RECV0 + 40),
            Seen::New,
            permit(),
        ))
        .await;
        run.epoch().await;
        let pinned = BTreeMap::from([(a, RECV0 + 40)]);
        assert_eq!(published_is_sql(&db, &run.cold, &r).await, pinned);
        db.refuse_insert_postgres("batch").await;
        run.clock.set(CLOCK0 + 600_000);
        // A hang guard, no clock in the assertion: the chain writes the cold row in its first try.
        tokio::time::timeout(Duration::from_secs(600), async {
            while !present(&db, a).await.contains(&id_hex(&e)) {}
        })
        .await
        .expect("the cold row of a not written in 600 s");
        let cold = run.cold.clone();
        run.crash().await;
        db.allow_insert_postgres("batch").await;
        assert_eq!(published_is_sql(&db, &cold, &r).await, pinned);

        // The next writer opens with what the crash left; its first epoch clears it.
        let run = Run::start(&db, CLOCK0 + 3_600_000, COLD_QUOTA_MAX).await;
        assert_eq!(published_is_sql(&db, &run.cold, &r).await, pinned);
        let cold = run.cold.clone();
        run.stop().await;
        assert!(published_is_sql(&db, &cold, &r).await.is_empty());
    }

    /// The kinds of the events of `many_months`: a regular kind and each kind of the restricted set, which is
    /// stored at its level like any kind (docs/spec/collect.md#restricted).
    const MONTH_KINDS: [u16; 5] = [1, 4, 78, 1059, 30078];

    /// `n` events, event `i` in partition `months[i % 242]` and of kind `MONTH_KINDS[i % 5]`, with the partition
    /// of each.
    async fn many_months(db: &TempDb, n: usize) -> Vec<(Event, u32)> {
        let months = all_months();
        let starts = month_starts(db, &months).await;
        let base = synthetic(1).remove(0);
        (0..n)
            .map(|i| {
                let mut e = base.clone();
                e.kind = bigbrotr_core::Kind(MONTH_KINDS[i % MONTH_KINDS.len()]);
                (month_event(&e, starts[i % 242], i, 16), months[i % 242])
            })
            .collect()
    }

    /// The rows of `table` FINAL by kind, as `(kind, rows, distinct ids)`.
    async fn by_kind(db: &TempDb, table: &str) -> Vec<(u16, u64, u64)> {
        db.clickhouse()
            .query(&format!(
                "SELECT kind, count(), uniqExact(id) FROM {table} FINAL GROUP BY kind ORDER BY kind"
            ))
            .fetch_all()
            .await
            .unwrap()
    }

    /// `(kind, rows, distinct ids)` of the input: one row per event.
    fn kinds_of(sent: &[(Event, u32)]) -> Vec<(u16, u64, u64)> {
        let mut n: BTreeMap<u16, u64> = BTreeMap::new();
        for (e, _) in sent {
            *n.entry(e.kind.0).or_default() += 1;
        }
        n.into_iter().map(|(k, c)| (k, c, c)).collect()
    }

    /// The hex ids of `table` FINAL, sorted, with each id as often as it has rows.
    async fn ids_of(db: &TempDb, table: &str) -> Vec<String> {
        db.clickhouse()
            .query(&format!("SELECT hex(id) FROM {table} FINAL ORDER BY 1"))
            .fetch_all()
            .await
            .unwrap()
    }

    fn sorted_ids(sent: &[(Event, u32)]) -> Vec<String> {
        let mut ids: Vec<String> = sent.iter().map(|(e, _)| id_hex(e)).collect();
        ids.sort();
        ids
    }

    // Property: one relay that sends, in one epoch, events of more than 100 partitions (101, and 1,000 events over
    // all 242) stops no chain: the epoch is acknowledged at once with W, each event and each sighting is stored once,
    // the restricted kinds among them like any kind, and the next epoch of another relay is acknowledged too.
    // ClickHouse refuses an insert into more than 100 partitions by default (code 252); the partition key holds at
    // most 242. Source of truth: the input list, compared by SQL with the rows FINAL; the partitions of the parts in
    // `system.parts`; docs/spec/data.md#partitions and docs/spec/collect.md#restricted.
    #[tokio::test]
    async fn many_months_in_one_epoch() {
        // A refused epoch is sent again for ever, so without a bound a regression hangs `cargo test` and never turns
        // the gate red. One such epoch took 88 to 95 s on the dev host under load; the bound is far above that.
        const ACK_MAX: Duration = Duration::from_secs(1_800);
        for (n, partitions) in [(101, 101), (1_000, 242)] {
            let db = TempDb::without_fsync().await;
            let rs = relays(&db, 2).await;
            let (hostile, other) = (rs[0], rs[1]);
            let sent = many_months(&db, n).await;
            let mut run = Run::start_hot(&db, CLOCK0, COLD_QUOTA_MAX, Hot::Every).await;
            for (i, (e, _)) in sent.iter().enumerate() {
                let recv = RECV0 + i64::try_from(i).unwrap();
                run.send(Item::Copy(
                    known_copy(e, hostile, recv),
                    Seen::New,
                    permit(),
                ))
                .await;
            }
            let w1 = RECV0 + 10_000;
            run.send(Item::Watermark(w1)).await;
            let ack = tokio::time::timeout(ACK_MAX, run.epoch())
                .await
                .unwrap_or_else(|_| {
                    panic!("{n}: epoch of {partitions} partitions not acknowledged in {ACK_MAX:?}: code 252?")
                });
            assert_eq!((ack.epoch, ack.w_ms), (1, w1), "{n}");
            assert_eq!(
                pg_count(
                    &db,
                    "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch"
                )
                .await,
                w1,
                "{n}"
            );
            for table in ["events", "sightings"] {
                assert_eq!(ids_of(&db, table).await, sorted_ids(&sent), "{n}: {table}");
                assert_eq!(by_kind(&db, table).await, kinds_of(&sent), "{n}: {table}");
                assert_eq!(
                    ch_count(
                        &db,
                        &format!(
                            "SELECT uniqExact(partition_id) FROM system.parts \
                             WHERE database = currentDatabase() AND table = '{table}' AND active"
                        )
                    )
                    .await,
                    partitions,
                    "{n}: {table}"
                );
            }
            assert_eq!(
                ch_count(
                    &db,
                    &format!(
                        "SELECT count() FROM sightings FINAL WHERE relay != {} OR method != 'req'",
                        hostile.0
                    )
                )
                .await,
                0,
                "{n}"
            );
            assert_eq!(
                ch_count(
                    &db,
                    "SELECT count() FROM events FINAL WHERE level != 'full'"
                )
                .await,
                0,
                "{n}"
            );

            // The chain goes on: the next epoch, of another relay, is acknowledged with its W.
            let next = month_event(&sent[0].0, 1_796_000_000, n, 16);
            run.send(Item::Copy(
                known_copy(&next, other, w1 + 1),
                Seen::New,
                permit(),
            ))
            .await;
            run.send(Item::Watermark(w1 + 2)).await;
            let ack = tokio::time::timeout(ACK_MAX, run.epoch())
                .await
                .unwrap_or_else(|_| panic!("{n}: next epoch not acknowledged in {ACK_MAX:?}"));
            assert_eq!((ack.epoch, ack.w_ms), (2, w1 + 2), "{n}");
            assert_eq!(
                ch_count(
                    &db,
                    &format!(
                        "SELECT count() FROM sightings FINAL WHERE relay = {}",
                        other.0
                    )
                )
                .await,
                1,
                "{n}"
            );
            run.stop().await;
            assert_eq!(broken(&db).await, [], "{n}");
        }
    }

    // Property: an epoch of 101 partitions that stops between two of its `events` inserts (one per partition)
    // acknowledges nothing and leaves no sighting without its body; after the restart, the relay serves the same
    // events again and the record holds each event and each sighting once, each body with the insert day of its first
    // row. Source of truth: the input list, compared by SQL with the rows FINAL; the order of the partitions, in
    // which the writer inserts (docs/spec/flow.md#epoch, step 2); docs/spec/data.md#events ("`ins` of a stored id").
    #[tokio::test]
    async fn many_months_stopped_between_partitions() {
        // 2025-01-01 to 2040-01-01: the inserts of the partitions from 202501 on are refused, the ones before them
        // (0, 1, and 2020 to 2024, in the order of the partition numbers) are written.
        const REFUSED: (u64, u64) = (1_735_689_600, 2_208_988_800);
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let sent = many_months(&db, 101).await;
        let written: Vec<(Event, u32)> =
            sent.iter().filter(|(_, m)| *m < 202_501).cloned().collect();
        assert_eq!(written.len(), 2 + 60);
        let add = format!(
            "ALTER TABLE events ADD CONSTRAINT refused CHECK NOT (created_at >= {} AND created_at < {})",
            REFUSED.0, REFUSED.1
        );
        db.clickhouse().query(&add).execute().await.unwrap();
        // The epoch as `chain::run` seals it with every month hot: each copy in the open epoch.
        let epoch = |number: u64, recv0: i64, seal_ms: i64, w_ms: i64| {
            let mut epoch = testkit::epoch(number);
            for (i, (e, _)) in sent.iter().enumerate() {
                let recv = recv0 + i64::try_from(i).unwrap();
                epoch.push(known_copy(e, relay, recv), Seen::New);
            }
            testkit::seal(&mut epoch, seal_ms, w_ms);
            epoch
        };
        let mut w = db.writer().await;
        assert!(w.commit(&epoch(1, RECV0, SEAL_MS, W_MS)).await.is_err());
        drop(w);
        assert_eq!(ids_of(&db, "events").await, sorted_ids(&written));
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 0);
        assert_eq!(sightings_without_event(&db).await, 0);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
        db.clickhouse()
            .query("ALTER TABLE events DROP CONSTRAINT refused")
            .execute()
            .await
            .unwrap();

        // The restart, a day later: a new writer numbers its first epoch after the last `batch` and `epoch_journal`
        // row (the cut epoch 1 left its journal row), and no W covers the rows, so the relay serves each again.
        let ack = db
            .writer()
            .await
            .commit(&epoch(2, CLOCK0 - 1_000, CLOCK0, CLOCK0))
            .await
            .unwrap();
        assert_eq!((ack.epoch, ack.w_ms), (2, CLOCK0));
        for table in ["events", "sightings"] {
            assert_eq!(ids_of(&db, table).await, sorted_ids(&sent), "{table}");
            assert_eq!(by_kind(&db, table).await, kinds_of(&sent), "{table}");
        }
        let day = SEAL_DAY + 1;
        let ins: Vec<(u16, u64)> = db
            .clickhouse()
            .query("SELECT ins, count() FROM events FINAL GROUP BY ins ORDER BY ins")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(
            ins,
            [
                (SEAL_DAY, u64::try_from(written.len()).unwrap()),
                (day, u64::try_from(sent.len() - written.len()).unwrap())
            ]
        );
        assert_eq!(
            ch_count(
                &db,
                &format!("SELECT count() FROM sightings FINAL WHERE ins != {day}")
            )
            .await,
            0
        );
        assert_eq!(broken(&db).await, []);
    }

    // chain::cold_total_quota_flushes_at_once. Property: hostile relays that send rows of many old months at once fill
    // the cold buffers up to the total quota, which the total never passes: a row moves its bytes from its permit to
    // the total while they fit, and `hold` is published at the first row that does not fit, which keeps its permit,
    // shrunk to its bytes. The rows sent while the total holds keep their permits and leave the total where it is,
    // also one that would fit once parts went out; so does a `neg` sighting, which has no permit. While it holds, each
    // epoch writes 4 cold parts without the 300 s wait, oldest first, and the permits of the rows of those parts stay
    // taken while it waits at its `batch` row and return with its acknowledgement; the hold ends once the total is
    // below 3/4 of the quota, and then no buffer goes out before its wait, and a row of a part not yet written keeps
    // its permit until its write. The published bytes of the relays add up to the total, the kept permits and the
    // `neg` sighting; `bb_store_cold_bytes` shows the total. Source of truth: the quota, `Pool::in_use` of the pool of
    // the permits, the parts read after each step, and docs/spec/flow.md#cold-quota (items 2 and 3, the end at 3/4).
    // Race: rows that come while the total holds, into buffers that the next epoch writes and that wait.
    #[tokio::test]
    async fn cold_total_quota_flushes_at_once() {
        const QUOTA: u64 = 2_000_000;
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let months: Vec<u32> = (2021..2024)
            .flat_map(|y| (1..=12).map(move |m| y * 100 + m))
            .collect();
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let pool = Pool::new(1 << 30, 0, 0);
        let in_use = || pool.in_use(PoolKind::Live);
        let relay_bytes = |c: &ColdBytes| c.relays.values().sum::<u64>();
        let mut run = Run::start(&db, CLOCK0, QUOTA).await;
        // The number of the next row.
        let n = std::cell::Cell::new(0);
        // The rows that keep their permits: the index of their month and their bytes.
        let mut kept: Vec<(usize, u64)> = Vec::new();
        // Sends row `n` of the month of index `i`, and returns the cold bytes before and after it.
        let send = async |run: &mut Run, i: usize| {
            let before = run.cold.borrow().clone();
            let e = month_event(&base, starts[i], n.get(), 20_000);
            let (p, _) = received(&pool, &e);
            let r = relays[n.get() % 3];
            run.send(Item::Copy(
                known_copy(&e, r, RECV0 + i64::try_from(n.get()).unwrap()),
                Seen::New,
                p,
            ))
            .await;
            run.settle().await;
            n.set(n.get() + 1);
            (before, run.cold.borrow().clone(), e)
        };
        let mut first = None;
        loop {
            let i = n.get() % months.len();
            let (before, c, e) = send(&mut run, i).await;
            first.get_or_insert(e);
            assert!(!before.hold && c.total <= QUOTA, "{c:?}");
            assert_eq!(run.gauge("bb_store_cold_bytes"), c.total);
            let bytes = relay_bytes(&c) - relay_bytes(&before);
            if before.total + bytes <= QUOTA {
                assert_eq!((c.total, in_use()), (before.total + bytes, 0), "{c:?}");
                assert_eq!(c.hold, c.total == QUOTA, "{c:?}");
            } else {
                assert!(c.hold, "{c:?}");
                assert_eq!((c.total, in_use()), (before.total, bytes), "{c:?}");
                kept.push((i, bytes));
            }
            if c.hold {
                break;
            }
        }
        // Rows that come while it holds: of the 3 months that the first epoch writes and of the last month.
        let at_hold = run.cold.borrow().total;
        for i in [0, 1, 2, months.len() - 1] {
            let held = in_use();
            let (before, c, _) = send(&mut run, i).await;
            let bytes = relay_bytes(&c) - relay_bytes(&before);
            assert!(c.hold && bytes > 20_000, "{c:?}");
            assert_eq!((c.total, in_use()), (at_hold, held + bytes), "{c:?}");
            kept.push((i, bytes));
        }
        // A `neg` sighting of the first body, which waits in the buffer of the first month.
        let first = first.unwrap();
        let mut map = Map::new();
        map.enter(&known_copy(&first, relays[0], RECV0), 1);
        let before = run.cold.borrow().clone();
        run.send(Item::Announced {
            id: map.known_id(&first.id).unwrap(),
            relay: relays[2],
            access: Access::Anon,
            recv_ms: RECV0 + i64::try_from(n.get()).unwrap(),
        })
        .await;
        run.settle().await;
        let c = run.cold.borrow().clone();
        assert_eq!(relay_bytes(&c) - relay_bytes(&before), 48);
        assert_eq!(c.total, at_hold, "{c:?}");
        // The bytes of the kept permits of the rows of the months not yet written.
        let kept_bytes = |kept: &[(usize, u64)], written: usize| -> u64 {
            kept.iter()
                .filter(|(i, _)| *i >= written)
                .map(|(_, b)| b)
                .sum()
        };
        assert_eq!(in_use(), kept_bytes(&kept, 0));
        assert_eq!(relay_bytes(&c), c.total + in_use() + 48);

        let mut seen = HashSet::new();
        let mut written = 0;
        while run.cold.borrow().hold {
            if written == 0 {
                // The first epoch waits at its `batch` row: the permits of its rows stay taken until its ack.
                hold_batch(&db).await;
                let due = run.deadline().await;
                run.clock.set(due);
                batch_waiter(&db, None).await;
                assert_eq!(in_use(), kept_bytes(&kept, 0));
                db.postgres().batch_execute("COMMIT").await.unwrap();
                let want = run.last + 1;
                ack_of(&mut run, want).await;
            } else {
                run.epoch().await;
            }
            let parts: Vec<String> = new_parts(&db, &mut seen).await.into_iter().collect();
            let want: Vec<String> = months[written..(written + 4).min(months.len())]
                .iter()
                .map(u32::to_string)
                .collect();
            assert_eq!(parts, want);
            written += want.len();
            // The permits of the rows of the written months returned with the acknowledgement.
            assert_eq!(in_use(), kept_bytes(&kept, written));
            let c = run.cold.borrow().clone();
            assert_eq!(c.hold, c.total >= QUOTA / 4 * 3, "{c:?}");
            assert!(c.total <= at_hold, "{c:?}");
            assert_eq!(run.gauge("bb_store_cold_bytes"), c.total);
            assert_eq!(relay_bytes(&c), c.total + in_use());
            if written == 4 {
                assert!(c.hold, "{c:?}");
                // A row that would fit now, as 4 parts went out, keeps its permit while the total holds.
                let held = in_use();
                let (before, c, _) = send(&mut run, months.len() - 2).await;
                let bytes = relay_bytes(&c) - relay_bytes(&before);
                assert!(c.total + bytes <= QUOTA, "{c:?}");
                assert_eq!((c.total, in_use()), (before.total, held + bytes), "{c:?}");
                kept.push((months.len() - 2, bytes));
            }
        }
        let c = run.cold.borrow().clone();
        assert!(c.total < QUOTA / 4 * 3 && c.total > 0, "{c:?}");
        // The rows of the last two months keep their permits after the hold, until their write.
        assert!(written < months.len() - 2, "{written}");
        let left = in_use();
        assert!(left >= kept_bytes(&kept, months.len() - 2) && left > 0);
        run.epoch().await;
        assert!(new_parts(&db, &mut seen).await.is_empty());
        assert_eq!(in_use(), left);
        run.stop().await;
        assert_eq!(in_use(), 0);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM events FINAL").await,
            u64::try_from(n.get()).unwrap()
        );
        assert_eq!(broken(&db).await, []);
    }

    // Property: a cold month goes out at 8,192 rows or 300 s after its first row, and not 1 ms before; at most 4 a
    // epoch, the one that waited longest first. A final session row, the change of the live `pos` that rides with it
    // and its cursor move wait while the relay has a cold row received before the end of the session, and land in the
    // epoch that writes those rows; a final row of
    // a relay without such rows goes at once. A crash before that leaves the open row, which the restart closes at
    // the relay's `pinned`. The same over random epochs: `random_epochs`, a test of its own so the two run side by
    // side. Source of truth: the rows the test sent, the rows read by SQL, and the invariants of `bigbrotr doctor`
    // (lane store-ops).
    #[tokio::test]
    async fn cold_flush_and_session_order() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 5).await;
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let months = vec![
            202_212, 202_304, 202_305, 202_306, 202_307, 202_308, 202_309, 202_310,
        ];
        let mut f = Feed {
            starts: month_starts(&db, &months).await,
            months,
            base: synthetic(1).remove(0),
            n: 0,
            recv: RECV0,
        };
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut seen = HashSet::new();

        // 8,192 rows: 8,191 wait, the next one sends the month.
        for _ in 0..8_191 {
            run.send(f.copy(r[0], 202_305, 10).0).await;
        }
        run.epoch().await;
        assert!(new_parts(&db, &mut seen).await.is_empty());
        run.send(f.copy(r[0], 202_305, 10).0).await;
        run.epoch().await;
        assert_eq!(
            new_parts(&db, &mut seen).await,
            BTreeSet::from(["202305".to_owned()])
        );
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM sightings WHERE created_at < 1700000000"
            )
            .await,
            8_192
        );

        // 300 s: six months whose first rows come 1 ms apart, newest month first.
        let t = run.clock.now();
        for (i, m) in [202_310, 202_309, 202_308, 202_307, 202_306, 202_304]
            .into_iter()
            .enumerate()
        {
            run.settle().await;
            run.clock.set(t + i64::try_from(i).unwrap());
            run.send(f.copy(r[1], m, 10).0).await;
        }
        run.epoch().await;
        run.epoch_at(t + 299_999).await;
        assert!(new_parts(&db, &mut seen).await.is_empty());
        let at = run.deadline().await;
        run.epoch_at(at).await;
        let first: BTreeSet<String> = ["202310", "202309", "202308", "202307"]
            .map(str::to_owned)
            .into();
        assert_eq!(new_parts(&db, &mut seen).await, first);
        run.epoch().await;
        let second: BTreeSet<String> = ["202306", "202304"].map(str::to_owned).into();
        assert_eq!(new_parts(&db, &mut seen).await, second);

        // r[2]: three cold rows inside its `req` session, then its final row and history move. r[3]: a final row with
        // no cold row. r[4]: cold rows received after its session ended come before its final row. Each final row
        // carries a change of its relay's live `pos`, which goes into the epoch of the row: with the row of r[2] it
        // waits.
        let t_from = 1_700_000_000;
        let open = |id, relay, started_ms| SessionRow {
            started_ms,
            ..session(id, relay, t_from, t_from + 10, Status::Open)
        };
        for (id, relay) in [(201, r[2]), (203, r[3]), (204, r[4])] {
            run.send(Item::Session(open(id, relay, f.recv), Change::Keep))
                .await;
        }
        let mut held = Vec::new();
        for _ in 0..3 {
            let (item, at) = f.copy(r[2], 202_212, 10);
            held.push(at);
            run.send(item).await;
        }
        let ended = f.recv + 1;
        f.recv = ended + 1;
        let (late, late_at) = f.copy(r[4], 202_212, 10);
        run.send(late).await;
        for (id, relay) in [(201, r[2]), (203, r[3]), (204, r[4])] {
            run.send(Item::Session(
                SessionRow {
                    started_ms: RECV0,
                    ended_ms: ended,
                    ..session(id, relay, t_from, t_from + 10, Status::Ok)
                },
                Change::Set(ended),
            ))
            .await;
            run.send(Item::Cursor(history(relay, t_from))).await;
        }
        run.send(Item::Watermark(f.recv + 1)).await;
        run.epoch().await;
        assert_eq!(status_of(&db, 201).await.0, "open");
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            None
        );
        assert_eq!(db.store().cursor(r[2], Stream::Live).await.unwrap(), None);
        assert_eq!(pinned_of(&db, r[2]).await, Some(held[0]));
        for (id, relay) in [(203, r[3]), (204, r[4])] {
            assert_eq!(status_of(&db, id).await, ("ok".to_owned(), ended));
            assert_eq!(
                db.store().cursor(relay, Stream::History).await.unwrap(),
                Some(i64::try_from(t_from).unwrap())
            );
            assert_eq!(
                db.store().cursor(relay, Stream::Live).await.unwrap(),
                Some(ended)
            );
        }
        assert_eq!(pinned_of(&db, r[4]).await, Some(late_at));
        let at = run.clock.now() + 300_000;
        run.epoch_at(at).await;
        assert_eq!(status_of(&db, 201).await, ("ok".to_owned(), ended));
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            Some(i64::try_from(t_from).unwrap())
        );
        assert_eq!(
            db.store().cursor(r[2], Stream::Live).await.unwrap(),
            Some(ended)
        );
        assert_eq!(present(&db, r[2]).await.len(), 3);
        assert_eq!(
            (pinned_of(&db, r[2]).await, pinned_of(&db, r[4]).await),
            (None, None)
        );

        // The crash while a final row waits: the restart closes the open row at `pinned`, before W.
        run.send(Item::Session(open(205, r[2], f.recv), Change::Keep))
            .await;
        let (item, pinned) = f.copy(r[2], 202_212, 10);
        run.send(item).await;
        run.send(Item::Session(
            SessionRow {
                started_ms: pinned - 1,
                ended_ms: pinned + 5,
                ..session(205, r[2], t_from, t_from + 10, Status::Ok)
            },
            Change::Keep,
        ))
        .await;
        run.send(Item::Watermark(pinned + 10)).await;
        run.epoch().await;
        assert_eq!(pinned_of(&db, r[2]).await, Some(pinned));
        run.crash().await;
        assert_eq!(db.writer().await.close_open_sessions().await.unwrap(), 1);
        assert_eq!(
            status_of(&db, 205).await,
            ("interrupted".to_owned(), pinned)
        );
        let invariants = invariants(&db).await;
        for name in ["sessions_beyond_data", "cursors_beyond_acknowledged"] {
            assert!(invariants.contains(&(name, 0)), "{name}: {invariants:?}");
        }
    }

    // Property: a month that is hot for only part of an epoch leaves no sighting in the record without its body. The
    // body of an event waits in the buffer of its cold month; the month turns hot, a known copy and a `neg`
    // announcement of the event go into the open epoch, and the month turns cold before the seal: the epoch that holds
    // the two sightings holds the body. The same holds when the month turns hot while the epoch before is sealed and
    // its transaction is refused; and a kill right after the month turned hot loses no row below `pinned`, so a
    // restart from `pinned` writes the event once. The writer runs as the user `collect`, with its grants. Source of
    // truth: the invariants of `bigbrotr doctor` (lane store-ops), the rows read by SQL, and docs/spec/flow.md#epoch
    // ("Hot and cold months").
    #[tokio::test]
    async fn hot_for_part_of_an_epoch() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let months = [202_305, 202_304, 202_303];
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let bytes = w.cold();
        let mut map = Map::new();
        let hot = |m: Option<u32>| Hot::History(m.into_iter().collect());
        let of = async |db: &TempDb, e: &Event, table: &str| {
            ch_count(
                db,
                &format!(
                    "SELECT count() FROM {table} FINAL WHERE hex(id) = '{}'",
                    id_hex(e)
                ),
            )
            .await
        };

        // The probe of the review: body, hot, known copy and `neg`, cold, seal.
        let x = month_event(&base, starts[0], 0, 40);
        let mut epoch = testkit::epoch(1);
        let a = known_copy(&x, r[0], RECV0);
        let seen = map.enter(&a, 1);
        assert!(matches!(seen, Seen::New), "{seen:?}");
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0);
        assert!(bytes.borrow().relays.contains_key(&r[0]));
        cold.set_hot(hot(Some(months[0])));
        let b = known_copy(&x, r[1], RECV0 + 1);
        let seen = map.enter(&b, 1);
        assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
        cold.copy(&mut epoch, b, seen, permit(), CLOCK0);
        // The buffer left with the copy, and its bytes with it.
        assert_eq!(*bytes.borrow(), ColdBytes::default());
        let known = map.known_id(&x.id).unwrap();
        cold.announced(&mut epoch, known, r[2], Access::Anon, RECV0 + 2, CLOCK0);
        cold.set_hot(hot(None));
        cold.fill(&mut epoch, CLOCK0, false);
        testkit::seal(&mut epoch, CLOCK0, RECV0 + 2);
        w.commit(&epoch).await.unwrap();
        map.confirm(1);
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (of(&db, &x, "events").await, of(&db, &x, "sightings").await),
            (1, 3)
        );
        assert_eq!(pinned_of(&db, r[0]).await, None);

        // The month turns hot and cold again while the epoch before is sealed and its transaction refused.
        let y = month_event(&base, starts[1], 1, 40);
        let mut epoch = testkit::epoch(2);
        let a = known_copy(&y, r[0], RECV0 + 3);
        let seen = map.enter(&a, 2);
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0);
        cold.fill(&mut epoch, CLOCK0, false);
        testkit::seal(&mut epoch, CLOCK0, RECV0 + 3);
        w.commit(&epoch).await.unwrap();
        map.confirm(2);
        assert_eq!(pinned_of(&db, r[0]).await, Some(RECV0 + 3));
        let mut sealed = testkit::epoch(3);
        cold.fill(&mut sealed, CLOCK0 + 2_000, false);
        testkit::seal(&mut sealed, CLOCK0 + 2_000, RECV0 + 3);
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&sealed).await.is_err());
        let mut epoch = testkit::epoch(4);
        cold.set_hot(hot(Some(months[1])));
        let b = known_copy(&y, r[1], RECV0 + 4);
        let seen = map.enter(&b, 4);
        assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
        cold.copy(&mut epoch, b, seen, permit(), CLOCK0 + 2_000);
        cold.set_hot(hot(None));
        db.allow_insert_postgres("batch").await;
        w.commit(&sealed).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(of(&db, &y, "sightings").await, 0);
        cold.fill(&mut epoch, CLOCK0 + 4_000, false);
        testkit::seal(&mut epoch, CLOCK0 + 4_000, RECV0 + 4);
        w.commit(&epoch).await.unwrap();
        map.confirm(4);
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (of(&db, &y, "events").await, of(&db, &y, "sightings").await),
            (1, 2)
        );
        assert_eq!(pinned_of(&db, r[0]).await, None);

        // The kill right after the month turned hot: the open epoch is lost, `pinned` still covers the body.
        let z = month_event(&base, starts[2], 2, 40);
        let mut epoch = testkit::epoch(5);
        let a = known_copy(&z, r[0], RECV0 + 5);
        let seen = map.enter(&a, 5);
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0 + 4_000);
        cold.fill(&mut epoch, CLOCK0 + 4_000, false);
        testkit::seal(&mut epoch, CLOCK0 + 4_000, RECV0 + 5);
        w.commit(&epoch).await.unwrap();
        let mut epoch = testkit::epoch(6);
        cold.set_hot(hot(Some(months[2])));
        let b = known_copy(&z, r[1], RECV0 + 6);
        let seen = map.enter(&b, 6);
        cold.copy(&mut epoch, b, seen, permit(), CLOCK0 + 4_000);
        drop((w, cold, epoch, map));
        assert_eq!(broken(&db).await, []);
        assert_eq!(of(&db, &z, "sightings").await, 0);
        assert_eq!(pinned_of(&db, r[0]).await, Some(RECV0 + 5));
        let (mut w, mut cold) = random_writer(&db).await;
        let mut epoch = testkit::epoch(6);
        cold.copy(
            &mut epoch,
            known_copy(&z, r[0], RECV0 + 5),
            Seen::New,
            permit(),
            CLOCK0 + 6_000,
        );
        cold.fill(&mut epoch, CLOCK0 + 6_000, true);
        testkit::seal(&mut epoch, CLOCK0 + 6_000, RECV0 + 6);
        w.commit(&epoch).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (of(&db, &z, "events").await, of(&db, &z, "sightings").await),
            (1, 1)
        );
        assert_eq!(pinned_of(&db, r[0]).await, None);
    }

    /// The pairs `(id, relay)` of the sightings of `db`.
    async fn sighting_keys(db: &TempDb) -> HashSet<(String, u32)> {
        db.clickhouse()
            .query("SELECT DISTINCT hex(id), relay FROM sightings")
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .collect()
    }

    // Property: a cursor move that deletes `wanted` rows commits only after every cold row of its relay sent before
    // it, so each announcer of a body keeps its `wanted` row or has its sighting, at every acknowledgement and after a
    // crash. The body of a cold month comes from S, A and B announced it: S's copy, the `neg` sightings of A and B,
    // then the moves that delete the three `wanted` rows, as collect sends them at the final row (docs/spec/
    // collect.md#nip77). The epoch acknowledged before the month goes out keeps all three rows; the epoch that writes
    // the month deletes them. A cold row of A sent after its move does not hold the move (else a relay that keeps
    // sending cold rows would hold its deletes for ever), and a move without `wanted` ids does not wait for cold rows.
    // A kill while the sightings wait in the cold buffer leaves all three rows. Source of truth: the `wanted` and
    // `sightings` rows read by SQL against the ids the test announced; the invariants of `bigbrotr doctor`.
    #[tokio::test]
    async fn wanted_delete_waits_for_cold_sightings() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let (s, a, b) = (r[0], r[1], r[2]);
        let months = [202_305, 202_304, 202_303];
        let starts = month_starts(&db, &months).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut map = Map::new();
        let at = std::time::SystemTime::UNIX_EPOCH;
        let delete = |relay: RelayId, e: &Event| CursorMove {
            relay,
            stream: Stream::History,
            pos: Change::Keep,
            pinned: Change::Keep,
            wanted: vec![e.id],
        };
        // S serves `e` (then `plain` goes), A and B announced it: their rows, then what collect sends at the final row
        // of S's session.
        let announce = |cold: &mut Cold,
                        epoch: &mut Epoch,
                        map: &mut Map,
                        e: &Event,
                        n: u64,
                        recv,
                        now,
                        plain: Option<CursorMove>| {
            let copy = known_copy(e, s, recv);
            let seen = map.enter(&copy, n);
            cold.copy(epoch, copy, seen, permit(), now);
            if let Some(c) = plain {
                cold.cursor(epoch, c);
            }
            let known = map.known_id(&e.id).unwrap();
            for relay in [a, b] {
                cold.announced(epoch, known, relay, Access::Anon, recv, now);
            }
            for relay in [s, a, b] {
                cold.cursor(epoch, delete(relay, e));
            }
        };
        let all = |e: &Event| -> BTreeSet<(String, u32)> {
            [s, a, b].iter().map(|r| (id_hex(e), r.0)).collect()
        };
        let mut number = 0;
        let commit = async |w: &mut Writer, mut epoch: Epoch, at: i64| {
            testkit::seal(&mut epoch, at, RECV0 + 100);
            w.commit(&epoch).await.unwrap();
        };

        let x = month_event(&base, starts[0], 0, 40);
        for relay in [s, a, b] {
            wanted::insert(
                db.postgres(),
                i32::try_from(relay.0).unwrap(),
                at,
                &[x.id.0],
            )
            .await
            .unwrap();
        }
        number += 1;
        let mut epoch = testkit::epoch(number);
        // A closed session of S, so its history cursor may move; then that move, without `wanted` ids, sent after S's
        // cold copy: it goes at once.
        let t_from = 1_700_000_000;
        cold.session(
            &mut epoch,
            SessionRow {
                started_ms: RECV0 - 10,
                ended_ms: RECV0 - 1,
                ..session(900, s, t_from, t_from + 1, Status::Ok)
            },
            Change::Keep,
        );
        let plain = Some(history(s, t_from));
        announce(
            &mut cold, &mut epoch, &mut map, &x, number, RECV0, CLOCK0, plain,
        );
        // A's cold row of another month, sent after its move, 1 ms later: its buffer is due 1 ms after `x`'s.
        let late = month_event(&base, starts[1], 1, 40);
        let copy = known_copy(&late, a, RECV0 + 1);
        let seen = map.enter(&copy, number);
        cold.copy(&mut epoch, copy, seen, permit(), CLOCK0 + 1);
        cold.fill(&mut epoch, CLOCK0 + 1, false);
        commit(&mut w, epoch, CLOCK0 + 1).await;
        map.confirm(number);
        assert_eq!(wanted_keys(&db).await, all(&x));
        assert!(sighting_keys(&db).await.is_empty());
        assert_eq!(
            db.store().cursor(s, Stream::History).await.unwrap(),
            Some(i64::try_from(t_from).unwrap())
        );
        number += 1;
        let mut epoch = testkit::epoch(number);
        cold.fill(&mut epoch, CLOCK0 + 299_999, false);
        commit(&mut w, epoch, CLOCK0 + 299_999).await;
        assert_eq!(wanted_keys(&db).await, all(&x));
        // `x`'s month goes out; A's later row stays and does not hold A's delete.
        number += 1;
        let mut epoch = testkit::epoch(number);
        cold.fill(&mut epoch, CLOCK0 + 300_000, false);
        commit(&mut w, epoch, CLOCK0 + 300_000).await;
        assert_eq!(wanted_keys(&db).await, BTreeSet::new());
        let seen = sighting_keys(&db).await;
        for (id, relay) in all(&x) {
            assert!(seen.contains(&(id, relay)), "{relay}: {seen:?}");
        }
        assert_eq!(pinned_of(&db, a).await, Some(RECV0 + 1));
        assert_eq!(broken(&db).await, []);

        // The kill while the sightings of `y` wait: every announcer keeps its `wanted` row.
        let y = month_event(&base, starts[2], 2, 40);
        for relay in [s, a, b] {
            wanted::insert(
                db.postgres(),
                i32::try_from(relay.0).unwrap(),
                at,
                &[y.id.0],
            )
            .await
            .unwrap();
        }
        number += 1;
        let mut epoch = testkit::epoch(number);
        announce(
            &mut cold,
            &mut epoch,
            &mut map,
            &y,
            number,
            RECV0 + 2,
            CLOCK0 + 300_000,
            None,
        );
        cold.fill(&mut epoch, CLOCK0 + 302_000, false);
        commit(&mut w, epoch, CLOCK0 + 302_000).await;
        assert_eq!(wanted_keys(&db).await, all(&y));
        drop((w, cold, map));
        let seen = sighting_keys(&db).await;
        let wanted = wanted_keys(&db).await;
        for key in all(&y) {
            assert!(
                wanted.contains(&key) || seen.contains(&key),
                "{key:?}: neither its wanted row nor its sighting"
            );
        }
        assert_eq!(broken(&db).await, []);
    }
}
