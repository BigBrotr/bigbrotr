//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;
#[path = "../../replay/tests/common/rounds.rs"]
mod rounds;

use std::collections::HashSet;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, Event, RelayId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Ack, Change, CursorMove, Epoch, SessionMethod, SessionRow, Stream};

use chain_common::*;

mod chain {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;
    use std::time::Duration;

    use bigbrotr_core::EventId;
    use bigbrotr_store::chain::{COLD_QUOTA_MAX, EPOCH_MIN, Inputs, Item};
    use bigbrotr_store::dedupe::Map;
    use bigbrotr_store::pg::rows::wanted;
    use bigbrotr_store::writer::{Cold, ColdBytes, Hot, WantedKeys, Writer};
    use proptest::prelude::*;
    use proptest::test_runner::{Config, RngSeed, TestRunner};
    use sha2::{Digest, Sha256};

    use super::*;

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
    const ANNOUNCE_POOL: usize = 120;

    #[derive(Clone, Debug)]
    struct Announce {
        /// `(event, relay, copies, lost)`: `copies` relays, from `relay` on, served the event. `lost`: the map holds
        /// its id no more, also when the store has it, so its body comes again.
        served: Vec<(usize, usize, usize, bool)>,
        /// `(event, relay, auth)`: an id that `relay` announced in a NIP-77 set.
        announced: Vec<(usize, usize, bool)>,
        /// The step whose right is revoked for the first commit; `None`: no failure.
        fault: Option<usize>,
        new_relay: bool,
    }

    fn announce() -> impl Strategy<Value = Announce> {
        let (event, relay) = (0..ANNOUNCE_POOL, 0..64usize);
        let lost = prop::bool::weighted(0.25);
        (
            prop::collection::vec((event.clone(), relay.clone(), 1..4usize, lost), 0..20),
            prop::collection::vec((event, relay, any::<bool>()), 0..12),
            prop::option::weighted(0.9, 0..STEPS.len()),
            any::<bool>(),
        )
            .prop_map(|(served, announced, fault, new_relay)| Announce {
                served,
                announced,
                fault,
                new_relay,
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

    // Property: no sighting is without its body, and a `neg` sighting is written only through a `KnownId` that the
    // dedupe map gave. Over 50 random epochs (`rounds::rounds`) with a failure at a random step or none, each retried,
    // `sightings_without_event` stays 0 after every failed and every acknowledged commit: with copies of new ids, of
    // ids that the map knows (the sighting alone) and of stored ids that the map lost (the body again), from relays old
    // and new to the writer, and also when an id is announced in the epoch that brings its body. The `neg` and
    // `neg_auth` rows of the record are exactly the announcements of ids the map knew, by the access of the session,
    // and an id the map did not know leaves no row. Source of truth: the anti-join of data.md#write-chain run by
    // ClickHouse, and the announcements the test made.
    #[test]
    fn announced_needs_known_id() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pool = synthetic(ANNOUNCE_POOL);
        let db = rt.block_on(TempDb::without_fsync());
        let relays = RefCell::new(rt.block_on(relays(&db, 3)));
        let writer = RefCell::new(rt.block_on(db.writer()));
        let map = RefCell::new(Map::new());
        let model = RefCell::new(Model::default());
        let cases = rounds::rounds(50);
        let mut runner = TestRunner::new(Config {
            cases,
            rng_seed: RngSeed::Fixed(rounds::seed()),
            ..Config::default()
        });
        runner
            .run(&announce(), |c| {
                let (mut w, mut map, mut m) =
                    (writer.borrow_mut(), map.borrow_mut(), model.borrow_mut());
                let mut relays = relays.borrow_mut();
                m.number += 1;
                let n = m.number;
                // A relay new to the writer, so that a failure of the relays step has a copy to refuse.
                let fresh = c.new_relay || c.fault.is_some_and(|f| STEPS[f] == "relays");
                if fresh {
                    let new = rt.block_on(relays_of(&db, &format!("epoch{n}.example.com"), 1));
                    relays.extend(new);
                }
                let last = relays.len() - 1;
                let mut epoch = testkit::epoch(n);
                for &(i, r, copies, lost) in &c.served {
                    for k in 0..copies {
                        let r = if fresh && k == 0 {
                            last
                        } else {
                            (r + k) % relays.len()
                        };
                        let a = copy(&pool[i], relays[r], 1_796_860_000_000);
                        let seen = if lost {
                            Seen::New
                        } else {
                            map.enter(&a, n, bigbrotr_store::dedupe::Hold::Arrival)
                        };
                        epoch.push(a, seen);
                    }
                }
                epoch.push_session(session(n, relays[last], 0, 1, Status::Ok));
                for &(i, r, auth) in &c.announced {
                    let Some(id) = map.known_id(&pool[i].id) else {
                        m.unknown += 1;
                        continue;
                    };
                    let relay = relays[r % relays.len()];
                    let (access, method) = if auth {
                        (Access::Auth, "neg_auth")
                    } else {
                        (Access::Anon, "neg")
                    };
                    epoch.push_announced(id, relay, access, 1_796_860_000_000);
                    m.neg
                        .insert((hex::encode_upper(pool[i].id.0), relay.0, method.to_owned()));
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

    /// The step of the clocks `Ticking` and `Gated`: an epoch transaction reads the clock at its start and before each
    /// `wanted` statement after its first, so the second read is past its 1.5 s: each transaction sends the one
    /// statement that it sends whatever the time, the first 500 keys it holds, whatever the speed of the engine.
    const TICK_MS: i64 = 2_000;
    // `Gated::release` counts on a tick of one epoch length.
    const _: () = assert!(EPOCH_MIN.as_secs() == 2);

    /// A clock of the chain whose every read is `TICK_MS` after the one before, and whose deadlines have passed.
    struct Ticking(std::sync::atomic::AtomicI64);

    impl Ticking {
        fn inputs() -> Inputs {
            Inputs {
                clock: Arc::new(Ticking(std::sync::atomic::AtomicI64::new(SEAL_MS))),
                ..Inputs::default()
            }
        }
    }

    impl bigbrotr_store::chain::Clock for Ticking {
        fn now_ms(&self) -> i64 {
            self.0
                .fetch_add(TICK_MS, std::sync::atomic::Ordering::SeqCst)
                + TICK_MS
        }

        fn until(&self, _: i64) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(std::future::ready(()))
        }
    }

    /// The ids of the `wanted` rows of `relay`, by SQL, in id order.
    async fn wanted_ids(db: &TempDb, relay: RelayId) -> Vec<EventId> {
        db.postgres()
            .query(
                "SELECT id FROM wanted WHERE relay = $1 ORDER BY id",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| EventId(r.get::<_, Vec<u8>>(0).try_into().unwrap()))
            .collect()
    }

    /// `n` ids in byte order, each a SHA-256 as an event id is.
    fn hashed_ids(n: u32) -> Vec<EventId> {
        let mut ids: Vec<EventId> = (0..n)
            .map(|i| EventId(Sha256::digest(i.to_be_bytes()).into()))
            .collect();
        ids.sort_unstable();
        ids
    }

    // Property: an epoch transaction sends no `wanted` statement after its first once it has used its time, and the
    // keys it did not reach go in the next epoch transactions, before their own and oldest first: of 1,200 keys of relay a, the first
    // transaction deletes the first 500 in key order, an empty epoch the next 500, and an epoch with 5 keys of relay b
    // the last 200 and those 5. No row of a key that no epoch named leaves. The same epoch sent again after its ack
    // deletes nothing more and leaves the waiting keys as they are: their watch does not change. Each transaction is
    // past its 1.5 s when it would send its first statement, as on a slow engine, and still sends it. Source of truth:
    // the `wanted` rows by SQL; the clock gives each transaction one statement of 500 keys (`Ticking`);
    // docs/spec/flow.md#epoch, step 5.
    #[tokio::test]
    async fn wanted_keys_wait_for_the_next_epochs() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 2).await;
        let (a, b) = (r[0], r[1]);
        let key = |r: RelayId| i32::try_from(r.0).unwrap();
        let at = std::time::SystemTime::UNIX_EPOCH;
        let ids = hashed_ids(1_210);
        let raw = |ids: &[EventId]| ids.iter().map(|i| i.0).collect::<Vec<_>>();
        wanted::insert(db.postgres(), key(a), at, &raw(&ids[..1_210]))
            .await
            .unwrap();
        wanted::insert(db.postgres(), key(b), at, &raw(&ids[..10]))
            .await
            .unwrap();
        let mut w = db.writer().await.with_inputs(Ticking::inputs());
        let mut keys = w.wanted_keys();
        let epoch = |n: u64, relay: RelayId, wanted: &[EventId]| {
            let mut e = testkit::epoch(n);
            e.push_cursor(CursorMove {
                wanted: wanted.to_vec(),
                ..history(relay, 1_700_000_000 - n)
            });
            testkit::seal(&mut e, SEAL_MS, W_MS);
            e
        };

        // Given from the last: the transaction deletes in key order.
        let mut asked = ids[..1_200].to_vec();
        asked.reverse();
        w.commit(&epoch(1, a, &asked)).await.unwrap();
        assert_eq!(keys.borrow_and_update().waiting, 700);
        assert_eq!(wanted_ids(&db, a).await, ids[500..1_210]);
        let second = epoch(2, a, &[]);
        w.commit(&second).await.unwrap();
        assert_eq!(keys.borrow_and_update().waiting, 200);
        assert_eq!(wanted_ids(&db, a).await, ids[1_000..1_210]);
        w.commit(&second).await.unwrap();
        assert!(!keys.has_changed().unwrap(), "sent again after its ack");
        assert_eq!(keys.borrow().waiting, 200);
        assert_eq!(wanted_ids(&db, a).await, ids[1_000..1_210]);
        w.commit(&epoch(3, b, &ids[..5])).await.unwrap();
        assert_eq!(keys.borrow_and_update().waiting, 0);
        assert_eq!(wanted_ids(&db, a).await, ids[1_200..1_210]);
        assert_eq!(wanted_ids(&db, b).await, ids[5..10]);
    }

    // Property: a chain whose producer closes ends with the epochs of its cold and held rows and does not wait for the
    // `wanted` keys that no transaction reached, so a backlog of keys does not hold a stop: of 1,200 keys, its one
    // transaction deletes the first 500, and the rows of the other 700 stay. Source of truth: the `wanted` rows by
    // SQL; docs/spec/flow.md#epoch, step 5 ("A crash or a stop does not wait for them").
    #[tokio::test]
    async fn stop_leaves_the_waiting_rows() {
        let db = TempDb::without_fsync().await;
        let a = relays(&db, 1).await[0];
        let ids = hashed_ids(1_200);
        let raw: Vec<[u8; 32]> = ids.iter().map(|i| i.0).collect();
        wanted::insert(
            db.postgres(),
            i32::try_from(a.0).unwrap(),
            std::time::SystemTime::UNIX_EPOCH,
            &raw,
        )
        .await
        .unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks, _) = tokio::sync::watch::channel(None);
        // No deadline passes: the close alone makes the epoch due, so one transaction runs.
        let w = db.writer().await.with_inputs(Inputs {
            clock: Arc::new(Gated {
                now: std::sync::atomic::AtomicI64::new(SEAL_MS),
                released: tokio::sync::watch::Sender::new(0),
            }),
            ..Inputs::default()
        });
        let chain = tokio::spawn(bigbrotr_store::chain::run(rx, w, acks));
        tx.send(Item::Cursor(CursorMove {
            wanted: ids.clone(),
            ..history(a, 1_700_000_000)
        }))
        .await
        .unwrap();
        drop(tx);
        chain.await.unwrap().unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        assert_eq!(wanted_ids(&db, a).await, ids[500..]);
    }

    /// The clock of `Ticking`, whose deadlines pass only when the test says: `release` lets the open epoch be due.
    /// `TICK_MS` is `EPOCH_MIN`, so a read after a release asks a deadline that it does not pass.
    struct Gated {
        now: std::sync::atomic::AtomicI64,
        released: tokio::sync::watch::Sender<i64>,
    }

    impl Gated {
        /// Every deadline that the chain asked before this call passes, and none that it asks after: a deadline is
        /// `EPOCH_MIN` after a read of the clock, at most the time now before this call and at least one tick later
        /// after it.
        fn release(&self) {
            let epoch = i64::try_from(EPOCH_MIN.as_millis()).unwrap();
            self.released
                .send_replace(self.now.load(std::sync::atomic::Ordering::SeqCst) + epoch);
        }
    }

    impl bigbrotr_store::chain::Clock for Gated {
        fn now_ms(&self) -> i64 {
            self.now
                .fetch_add(TICK_MS, std::sync::atomic::Ordering::SeqCst)
                + TICK_MS
        }

        fn until(&self, at_ms: i64) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            let mut released = self.released.subscribe();
            Box::pin(async move {
                let _ = released.wait_for(|&r| r >= at_ms).await;
            })
        }
    }

    /// `n` ids in byte order: the 4 bytes of each number of `from..to`, big-endian, then zeros. No `wanted` row has
    /// them unless the test writes one.
    fn counted_ids(from: u32, to: u32) -> Vec<EventId> {
        (from..to)
            .map(|n| {
                let mut id = [0; 32];
                id[..4].copy_from_slice(&n.to_be_bytes());
                EventId(id)
            })
            .collect()
    }

    // Property: at most 1,000,000 `wanted` keys wait in the writer, as many as one buffer of an epoch holds, and the
    // keys dropped past them are the newest, by the epoch that brought them and not by their bytes. Epoch 1 has
    // 1,000,400 keys (A): its transaction deletes the first 500, and 999,900 wait. Epoch 2 has 700 keys (B) whose ids
    // sort before every id of A: its transaction deletes the next 500 of A, 1,000,000 keys wait, and the 100 dropped
    // are of B, so the next transaction deletes the next 500 of A, the oldest that wait. A writer that dropped the
    // oldest keys, or those with the highest ids, would leave rows of A[1,000..1,010] there. The rows of the dropped
    // keys stay. Source of truth: the count of the waiting keys (`Writer::wanted_keys`) and the `wanted` rows by SQL;
    // docs/spec/flow.md#wanted-delete.
    #[tokio::test]
    async fn wanted_keys_past_the_limit_are_dropped() {
        let db = TempDb::without_fsync().await;
        let a = relays(&db, 1).await[0];
        let ids = counted_ids(0, 1_001_100);
        let (b_keys, a_keys) = ids.split_at(700);
        // Rows of the last 10 keys of B, which are dropped, and of A[..10], A[500..510] and A[1,000..1,010]: the first
        // 10 keys of each of the three transactions.
        let rows: Vec<[u8; 32]> = [
            &b_keys[690..],
            &a_keys[..10],
            &a_keys[500..510],
            &a_keys[1_000..1_010],
        ]
        .concat()
        .iter()
        .map(|i| i.0)
        .collect();
        wanted::insert(
            db.postgres(),
            i32::try_from(a.0).unwrap(),
            std::time::SystemTime::UNIX_EPOCH,
            &rows,
        )
        .await
        .unwrap();
        let mut w = db.writer().await.with_inputs(Ticking::inputs());
        let epoch = |n: u64, wanted: &[EventId]| {
            let mut e = testkit::epoch(n);
            if !wanted.is_empty() {
                e.push_cursor(CursorMove {
                    wanted: wanted.to_vec(),
                    ..history(a, 1_700_000_000 - n)
                });
            }
            testkit::seal(&mut e, SEAL_MS, W_MS);
            e
        };
        w.commit(&epoch(1, a_keys)).await.unwrap();
        assert_eq!(w.wanted_keys().borrow().waiting, 999_900);
        assert_eq!(
            wanted_ids(&db, a).await,
            [&b_keys[690..], &a_keys[500..510], &a_keys[1_000..1_010]].concat()
        );
        w.commit(&epoch(2, b_keys)).await.unwrap();
        assert_eq!(w.wanted_keys().borrow().waiting, 1_000_000);
        assert_eq!(
            wanted_ids(&db, a).await,
            [&b_keys[690..], &a_keys[1_000..1_010]].concat()
        );
        w.commit(&epoch(3, &[])).await.unwrap();
        assert_eq!(w.wanted_keys().borrow().waiting, 999_500);
        assert_eq!(wanted_ids(&db, a).await, b_keys[690..]);
    }

    // Property: a stop does not wait for the `wanted` keys that wait in the writer, also when 1,000,000 of them wait:
    // the first epoch has 1,005,000 keys, so 1,000,000 wait after it. The chain then takes a watermark, and at the
    // close of the producer it commits one more epoch, with that watermark, and returns. Each transaction deletes 500
    // keys (`Gated`, as `Ticking`), so a chain that took no row while 1,000,000 keys wait would need one more epoch
    // before it took the watermark, and here, with no deadline passed, it would commit none. Source of truth: the
    // `batch` rows by SQL and the last `Ack`; docs/spec/flow.md#wanted-delete ("a stop never waits for a key") and
    // the 30 s of docs/spec/collect.md#start-stop-crash.
    #[tokio::test]
    async fn stop_with_a_million_keys_waiting() {
        let db = TempDb::without_fsync().await;
        let a = relays(&db, 1).await[0];
        let clock = Arc::new(Gated {
            now: std::sync::atomic::AtomicI64::new(SEAL_MS),
            released: tokio::sync::watch::Sender::new(0),
        });
        let w = db.writer().await.with_inputs(Inputs {
            clock: clock.clone(),
            ..Inputs::default()
        });
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks_tx, mut acks) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(bigbrotr_store::chain::run(rx, w, acks_tx));
        tx.send(Item::Cursor(CursorMove {
            wanted: counted_ids(0, 1_005_000),
            ..history(a, 1_700_000_000)
        }))
        .await
        .unwrap();
        // The chain has taken the cursor: the epoch that it opened holds it.
        while tx.capacity() < tx.max_capacity() {
            tokio::task::yield_now().await;
        }
        clock.release();
        let first = acks.wait_for(Option::is_some).await.unwrap().unwrap();
        // The chain takes the watermark while 1,000,000 keys wait; the deadline only ends a test that hangs.
        tx.send(Item::Watermark(W_MS)).await.unwrap();
        let taken = async {
            while tx.capacity() < tx.max_capacity() {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(300), taken)
            .await
            .expect("no row taken while keys wait");
        drop(tx);
        chain.await.unwrap().unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 2);
        let last = acks.borrow().unwrap();
        assert!(last.epoch > first.epoch, "{first:?}, then {last:?}");
        assert_eq!(last.w_ms, W_MS);
    }

    // Property: what collect reads on `Writer::wanted_keys` at each acknowledgement of a running chain is the number of
    // `wanted` keys that its epochs sent, less those whose rows the transactions deleted and those dropped past the
    // limit, and the limit that the writer was given. Bodies come faster than the keys go, the hostile case of #1855:
    // epochs of 1,200, 600 and 900 keys, one statement of 500 keys per transaction (`Gated`), a limit lowered to 1,000.
    // The third ack drops the newest 200 keys, two empty epochs take the waiting keys to 0, and the rows of the dropped
    // keys stay. The value of an epoch is there when its ack is, and an ack that leaves the number as it was does not
    // change the watch. The sender ends with the chain. Source of truth: the keys the test sent, and the rows that left
    // `wanted`, by SQL; docs/spec/flow.md#wanted-delete.
    #[tokio::test]
    async fn wanted_keys_on_the_watch_at_each_ack() {
        const LIMIT: usize = 1_000;
        let db = TempDb::without_fsync().await;
        let a = relays(&db, 1).await[0];
        let ids = counted_ids(0, 2_700);
        let raw: Vec<[u8; 32]> = ids.iter().map(|i| i.0).collect();
        wanted::insert(
            db.postgres(),
            i32::try_from(a.0).unwrap(),
            std::time::SystemTime::UNIX_EPOCH,
            &raw,
        )
        .await
        .unwrap();
        let clock = Arc::new(Gated {
            now: std::sync::atomic::AtomicI64::new(SEAL_MS),
            released: tokio::sync::watch::Sender::new(0),
        });
        let w = db
            .writer()
            .await
            .with_inputs(Inputs {
                clock: clock.clone(),
                ..Inputs::default()
            })
            .with_wanted_limit(LIMIT);
        let mut keys = w.wanted_keys();
        assert_eq!(
            *keys.borrow_and_update(),
            WantedKeys {
                waiting: 0,
                limit: LIMIT
            }
        );
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let (acks_tx, mut acks) = tokio::sync::watch::channel(None);
        let chain = tokio::spawn(bigbrotr_store::chain::run(rx, w, acks_tx));
        // (the keys of the epoch, the keys dropped at its ack, the keys that wait after it)
        let epochs: [(&[EventId], usize, usize); 6] = [
            (&ids[..1_200], 0, 700),
            (&ids[1_200..1_800], 0, 800),
            (&ids[1_800..], 200, LIMIT),
            (&[], 0, 500),
            (&[], 0, 0),
            (&[], 0, 0),
        ];
        let (mut sent, mut dropped, mut last) = (0, 0, 0);
        for (n, (wanted, drops, waiting)) in (1_u64..).zip(epochs) {
            if !wanted.is_empty() {
                tx.send(Item::Cursor(CursorMove {
                    wanted: wanted.to_vec(),
                    ..history(a, 1_700_000_000 - n)
                }))
                .await
                .unwrap();
                // The open epoch holds the keys before its deadline passes.
                while tx.capacity() < tx.max_capacity() {
                    tokio::task::yield_now().await;
                }
            }
            clock.release();
            last = acks
                .wait_for(|a| a.is_some_and(|a: Ack| a.epoch > last))
                .await
                .unwrap()
                .unwrap()
                .epoch;
            sent += wanted.len();
            dropped += drops;
            let left = wanted_ids(&db, a).await.len();
            let deleted = ids.len() - left;
            assert_eq!(keys.has_changed().unwrap(), n <= 5, "epoch {n}");
            let got = *keys.borrow_and_update();
            assert_eq!(
                got,
                WantedKeys {
                    waiting,
                    limit: LIMIT
                },
                "epoch {n}"
            );
            assert_eq!(got.waiting, sent - deleted - dropped, "epoch {n}");
        }
        // Only the rows of the dropped keys, the newest 200 of the third epoch, stay.
        assert_eq!(wanted_ids(&db, a).await, ids[2_500..]);
        drop(tx);
        chain.await.unwrap().unwrap();
        assert!(keys.changed().await.is_err(), "the sender ended");
    }

    /// A PostgreSQL of the test's own (docs/spec/code.md#own-engine, case 3): a container `t_<unix>_<random>` of the
    /// image of the `postgres` service of compose.yaml, on a port of 127.0.0.1 that Docker chooses, with the
    /// settings of an installation. It starts under the `mem_limit` of compose.yaml and runs under the
    /// PostgreSQL share of the staging of v0.2 from `limit` on. `Drop` removes the container and its volume.
    struct Share {
        name: String,
        /// The admin URL, with no database.
        url: String,
        /// The PostgreSQL share of `memory = "9GB"`, in bytes.
        memory: u64,
    }

    impl Share {
        fn start() -> Share {
            let read = |file: &str| {
                std::fs::read_to_string(format!("{}/../../{file}", env!("CARGO_MANIFEST_DIR")))
                    .unwrap()
            };
            let dev = read("compose.yaml");
            let dev = dev.split("\n  postgres:\n").nth(1).unwrap();
            let dev = dev.split("\n\n").next().unwrap();
            let value = |block: &str, key: &str| {
                block
                    .lines()
                    .find_map(|l| l.trim().strip_prefix(key))
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            let image = value(dev, "image:");
            let start_memory = value(dev, "mem_limit:");
            let memory = 205_575_490;
            let settings = bigbrotr_store::pg::server_settings(memory);
            let [buffers, work] = settings.map(|(name, value)| format!("{name}={value}"));
            let name = testkit::fresh_name();
            let docker = |args: &[&str]| {
                let out = std::process::Command::new("docker")
                    .args(args)
                    .output()
                    .unwrap();
                (
                    out.status.success(),
                    String::from_utf8_lossy(&out.stdout).trim().to_owned(),
                )
            };
            let (ran, _) = docker(&[
                "run",
                "-d",
                "--name",
                &name,
                "--memory",
                &start_memory,
                "-p",
                "127.0.0.1::5432",
                "-e",
                "POSTGRES_USER=bigbrotr",
                "-e",
                "POSTGRES_PASSWORD=bigbrotr",
                &image,
                "postgres",
                "-c",
                &buffers,
                "-c",
                &work,
            ]);
            let mut share = Share {
                url: String::new(),
                name,
                memory,
            };
            assert!(ran, "docker run {}", share.name);
            let (_, port) = docker(&["port", &share.name, "5432/tcp"]);
            // Ready when the server takes TCP connections: the first server of the image listens on its socket only.
            // Each probe is a docker command, so the loop needs no pause; the deadline only ends a hang.
            let deadline = std::time::Instant::now() + Duration::from_secs(300);
            while !docker(&[
                "exec",
                &share.name,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-p",
                "5432",
                "-U",
                "bigbrotr",
            ])
            .0
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{} not ready",
                    share.name
                );
            }
            share.url = format!("postgres://bigbrotr:bigbrotr@{port}/postgres");
            // The server has a limit from its start (`memory.max` is a number), above the one of staging.
            let max = share.memory_max();
            assert!(max > share.memory, "{max}");
            share
        }

        /// The memory limit that the server runs under, in bytes, as its cgroup reads it.
        fn memory_max(&self) -> u64 {
            let out = std::process::Command::new("docker")
                .args(["exec", &self.name, "cat", "/sys/fs/cgroup/memory.max"])
                .output()
                .unwrap();
            let max = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            max.parse()
                .unwrap_or_else(|_| panic!("memory.max of {}: {max:?}", self.name))
        }

        /// The plans that auto_explain logged of the statements whose text starts with `text`, from the log of the
        /// container, once at least `n` are there. The log of a statement comes after its answer, so the read waits
        /// for them; the deadline only ends a hang.
        fn plans(&self, text: &str, n: usize) -> Vec<String> {
            let deadline = std::time::Instant::now() + Duration::from_secs(300);
            loop {
                let out = std::process::Command::new("docker")
                    .args(["logs", &self.name])
                    .output()
                    .unwrap();
                assert!(out.status.success(), "logs of {}", self.name);
                // The server logs on stderr; an entry starts with its time, and its next lines start with a tab.
                let log = String::from_utf8_lossy(&out.stderr).into_owned();
                let mut entries: Vec<String> = Vec::new();
                for line in log.lines() {
                    match entries.last_mut() {
                        Some(entry) if line.starts_with('\t') => {
                            entry.push('\n');
                            entry.push_str(line);
                        }
                        _ => entries.push(line.to_owned()),
                    }
                }
                let query = format!("Query Text: {text}");
                let plans: Vec<String> = entries
                    .into_iter()
                    .filter(|e| e.contains(" plan:") && e.contains(&query))
                    .collect();
                if plans.len() >= n {
                    return plans;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{} plans of {text}",
                    plans.len()
                );
            }
        }

        /// Sets the `mem_limit` of staging on the running container, with swap as Compose gives it (as much again).
        /// Before it the server loads the rows of a test under the limit of compose.yaml: a bulk load and an index
        /// build fill the cgroup with dirty pages faster than a busy disk writes them, and at the limit of staging the
        /// kernel killed the server in the index build, 42 MB of anonymous memory (measured on this host in a full run
        /// of these tests). Call it after a `CHECKPOINT`: the pages it leaves are clean, and the kernel drops them to
        /// fit the limit.
        fn limit(&self) {
            let out = std::process::Command::new("docker")
                .args([
                    "update",
                    "--memory",
                    &self.memory.to_string(),
                    "--memory-swap",
                    &(2 * self.memory).to_string(),
                    &self.name,
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            // The kernel rounds the limit down to a page.
            let max = self.memory_max();
            assert!(max <= self.memory && self.memory - max < 65_536, "{max}");
        }

        /// `oom_kill` of `memory.events` in the cgroup of the container, as the container reads its own.
        fn oom_kill(&self) -> u64 {
            let out = std::process::Command::new("docker")
                .args(["exec", &self.name, "cat", "/sys/fs/cgroup/memory.events"])
                .output()
                .unwrap();
            assert!(out.status.success(), "memory.events of {}", self.name);
            String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .find_map(|l| l.strip_prefix("oom_kill "))
                .unwrap()
                .parse()
                .unwrap()
        }
    }

    impl Drop for Share {
        fn drop(&mut self) {
            let _ = std::process::Command::new("docker")
                .args(["rm", "-f", "-v", &self.name])
                .output();
        }
    }

    /// The keys `(id, relay)` of the `wanted` rows of the share test: `n` gives the SHA-256 of its 4 bytes, on the
    /// relay `n % 6`.
    fn share_key(n: u32, relays: &[RelayId]) -> (RelayId, EventId) {
        (
            relays[usize::try_from(n % 6).unwrap()],
            EventId(Sha256::digest(n.to_be_bytes()).into()),
        )
    }

    /// How many of `keys` have a `wanted` row, by SQL.
    async fn wanted_of(db: &TempDb, keys: &[(RelayId, EventId)]) -> i64 {
        let ids: Vec<&[u8]> = keys.iter().map(|k| &k.1.0[..]).collect();
        let relays: Vec<i32> = keys.iter().map(|k| i32::try_from(k.0.0).unwrap()).collect();
        db.postgres()
            .query_one(
                "SELECT count(*) FROM wanted w JOIN unnest($1::bytea[], $2::integer[]) AS k(id, relay) \
                 ON w.id = k.id AND w.relay = k.relay",
                &[&ids, &relays],
            )
            .await
            .unwrap()
            .get(0)
    }

    // Property: on a PostgreSQL with the memory limit and the `shared_buffers` of staging and 5,000,000 `wanted` rows
    // in random key order, an epoch with 1,000,000 `wanted` keys, as many as one buffer of an epoch holds, commits at
    // its first attempt. Its transaction sends one `wanted` statement, of the first 500 keys in its order (the clock
    // `Ticking` is past the 1.5 s after it), and PostgreSQL runs it by the primary key of `wanted`: an index lookup per
    // key, no scan of the table and no hash (the plan that auto_explain logs). Those 500 rows go and no other; the next
    // epoch deletes the next 500 the same way. The kernel kills no process of that server: `oom_kill` stays 0 in its
    // cgroup. No time is judged here: the time of a statement on that share is measured outside the gate (#1782, its
    // PR). Source of truth: the `wanted` rows by SQL, the plans in the log of the server, `memory.events` of the
    // cgroup; #1782 (at this limit three backends were killed, each in one delete of the keys of an epoch, planned as a
    // hash of the whole table); docs/spec/flow.md#wanted-delete.
    #[tokio::test]
    async fn wanted_delete_inside_the_staging_share() {
        let share = Share::start();
        let db = TempDb::on_postgres(&share.url).await;
        let r = relays(&db, 6).await;
        let relays: Vec<i32> = r.iter().map(|r| i32::try_from(r.0).unwrap()).collect();
        // A table in arrival order, as collect fills it: the rows first, then the primary key, which PostgreSQL builds
        // by one sort (an insert in random key order through the index takes minutes at 32 MB of buffers).
        db.postgres()
            .batch_execute("SET session_replication_role = replica; ALTER TABLE wanted DROP CONSTRAINT wanted_pkey")
            .await
            .unwrap();
        db.postgres()
            .execute(
                "INSERT INTO wanted (id, relay, at) \
                 SELECT sha256(int4send(n)), ($1::integer[])[n % 6 + 1], now() FROM generate_series(0, 4999999) AS n",
                &[&relays],
            )
            .await
            .unwrap();
        db.postgres()
            .batch_execute(
                "SET session_replication_role = DEFAULT; \
                 ALTER TABLE wanted ADD CONSTRAINT wanted_pkey PRIMARY KEY (id, relay)",
            )
            .await
            .unwrap();
        // VACUUM runs in no transaction, so in a statement of its own.
        db.postgres()
            .batch_execute("VACUUM ANALYZE wanted")
            .await
            .unwrap();
        // The sessions opened after this, the writer's, log the plan of each statement. Then the limit of staging.
        let name: String = db
            .postgres()
            .query_one("SELECT current_database()", &[])
            .await
            .unwrap()
            .get(0);
        for set in [
            "session_preload_libraries = auto_explain",
            "auto_explain.log_min_duration = 0",
            "auto_explain.log_parameter_max_length = 0",
        ] {
            db.postgres()
                .batch_execute(&format!("ALTER DATABASE \"{name}\" SET {set}"))
                .await
                .unwrap();
        }
        db.postgres().batch_execute("CHECKPOINT").await.unwrap();
        share.limit();
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM wanted").await,
            5_000_000
        );

        // The order of the transaction: by relay, then by id.
        let mut keys: Vec<(RelayId, EventId)> = (0..1_000_000).map(|n| share_key(n, &r)).collect();
        keys.sort_unstable();
        let mut by_relay: BTreeMap<RelayId, Vec<EventId>> = BTreeMap::new();
        for &(relay, id) in &keys {
            by_relay.entry(relay).or_default().push(id);
        }
        let mut epoch = testkit::epoch(1);
        for (relay, wanted) in by_relay {
            epoch.push_cursor(CursorMove {
                wanted,
                ..history(relay, 1_700_000_000)
            });
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        let mut w = db.writer().await.with_inputs(Ticking::inputs());
        w.commit(&epoch).await.unwrap();
        assert_eq!(w.wanted_keys().borrow().waiting, 999_500);
        assert_eq!(wanted_of(&db, &keys[..500]).await, 0);
        assert_eq!(wanted_of(&db, &keys[500..1_500]).await, 1_000);
        let mut next = testkit::epoch(2);
        testkit::seal(&mut next, SEAL_MS, W_MS);
        w.commit(&next).await.unwrap();
        assert_eq!(w.wanted_keys().borrow().waiting, 999_000);
        assert_eq!(wanted_of(&db, &keys[500..1_000]).await, 0);
        assert_eq!(
            pg_count(&db, "SELECT count(*) FROM wanted").await,
            4_999_000
        );

        let plans = share.plans("DELETE FROM wanted", 2);
        assert_eq!(plans.len(), 2, "{plans:#?}");
        for plan in &plans {
            // The keys of the statement: the rows of `unnest`, which the planner counts from the array it got.
            let keys = plan.lines().find(|l| l.contains("Function Scan on d "));
            assert!(keys.is_some_and(|l| l.contains(" rows=500 ")), "{plan}");
            assert!(
                plan.contains("Index Scan using wanted_pkey on wanted"),
                "{plan}"
            );
            assert!(
                !plan.contains("Seq Scan") && !plan.contains("Hash"),
                "{plan}"
            );
        }
        assert_eq!(share.oom_kill(), 0);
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
            let due = run.deadline().await;
            let want = run.number(due);
            assert_eq!(*running.borrow(), None, "idle before epoch {want}");
            assert_eq!(batch_rows(&db, want).await, 0);
            hold_batch(&db).await;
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
        let last = run.number(run.clock.now());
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
        let want = run.number(due);
        assert_eq!(batch_rows(&db, want).await, 0);
        assert_eq!(*running.borrow(), Some(time_of(due)), "sent again");
        let late = running.clone();
        assert_eq!(*late.borrow(), Some(time_of(due)), "made during the hold");

        drop((running, late));
        db.postgres().batch_execute("COMMIT").await.unwrap();
        ack_of(&mut run, want).await;
        // The clock is past the next deadline, so the next epoch goes at once.
        let next = run.number(due + 10_000);
        ack_of(&mut run, next).await;
        assert_eq!(batch_rows(&db, want).await, 1);
        assert_eq!(batch_rows(&db, next).await, 1);
        run.stop().await;
    }

    /// The rows of `open_epoch`, by number.
    async fn open_rows(db: &TempDb) -> Vec<(u64, String)> {
        db.postgres()
            .query("SELECT epoch, writer FROM open_epoch ORDER BY epoch", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| (u64::try_from(r.get::<_, i64>(0)).unwrap(), r.get(1)))
            .collect()
    }

    // Property: an epoch of collect holds its number in `open_epoch` from its take to its acknowledgement: after it,
    // `batch` has the number and `open_epoch` no row of collect, for an epoch with a body and for one with no row. A
    // transaction that PostgreSQL cancels leaves the row, and the epoch sent again has the same number, its seal time. A
    // clean stop leaves no row. A number that a killed writer left is released by the start of the next one, after it
    // completed the journal row of that epoch. The row of an import stays through all of it. Restricted: with no right to
    // write `open_epoch`, nothing of the epoch is sent. Source of truth: the clock of the test, and `open_epoch`,
    // `batch`, `epoch_journal` and `events` by SQL.
    #[tokio::test]
    async fn ack_frees_the_number() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let events = synthetic(3);
        let import = (5, "import:9".to_owned());
        let import_only = [import.clone()];
        db.postgres()
            .execute("INSERT INTO open_epoch VALUES (5, 'import:9')", &[])
            .await
            .unwrap();
        let collect = |epoch: u64| (epoch, "collect".to_owned());
        let mut run = Run::start_hot(&db, CLOCK0, COLD_QUOTA_MAX, Hot::Every).await;
        for e in [None, Some(&events[0])] {
            if let Some(e) = e {
                run.send(Item::Copy(copy(e, relay, RECV0), Seen::New, permit()))
                    .await;
            }
            let ack = run.epoch().await;
            assert_eq!(batch_rows(&db, ack.epoch).await, 1);
            assert_eq!(open_rows(&db).await, import_only);
        }

        // The transaction fails: the row stays, and the retry has the number.
        hold_batch(&db).await;
        let due = run.deadline().await;
        let number = u64::try_from(due).unwrap();
        run.clock.set(due);
        let first = batch_waiter(&db, None).await;
        assert_eq!(open_rows(&db).await, [import.clone(), collect(number)]);
        run.clock.set(due + 500);
        db.postgres()
            .execute("SELECT pg_cancel_backend($1)", &[&first])
            .await
            .unwrap();
        batch_waiter(&db, Some(first)).await;
        assert_eq!(open_rows(&db).await, [import.clone(), collect(number)]);
        assert_eq!(batch_rows(&db, number).await, 0);
        db.postgres().batch_execute("COMMIT").await.unwrap();
        ack_of(&mut run, number).await;
        assert_eq!(open_rows(&db).await, import_only);

        // No right on `open_epoch`: no number, and nothing of the epoch is sent.
        db.refuse_insert_postgres("open_epoch").await;
        run.send(Item::Copy(
            copy(&events[1], relay, RECV0),
            Seen::New,
            permit(),
        ))
        .await;
        let takes = || run.gauge("bb_store_chain_seconds_count{step=\"open_epoch\"}");
        let before = takes();
        let due = {
            run.settle().await;
            run.deadline.borrow().unwrap()
        };
        run.clock.set(due);
        while takes() < before + 2 {
            tokio::task::yield_now().await;
        }
        assert_eq!(open_rows(&db).await, import_only);
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 1);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM epoch_journal").await, 0);
        db.allow_insert_postgres("open_epoch").await;
        ack_of(&mut run, u64::try_from(due).unwrap()).await;
        run.stop().await;
        assert_eq!(open_rows(&db).await, import_only, "a clean stop");

        // The kill: the number of the cut epoch stays open until the next start.
        let mut run = Run::start_hot(&db, CLOCK0 + 60_000, COLD_QUOTA_MAX, Hot::Every).await;
        db.revoke_insert("sightings").await;
        run.send(Item::Copy(
            copy(&events[2], relay, RECV0),
            Seen::New,
            permit(),
        ))
        .await;
        let cut = run.deadline().await;
        run.clock.set(cut);
        while ch_count(&db, "SELECT count() FROM events").await < 3 {
            tokio::task::yield_now().await;
        }
        run.crash().await;
        let cut = u64::try_from(cut).unwrap();
        assert_eq!(open_rows(&db).await, [import.clone(), collect(cut)]);
        db.grant_insert("sightings").await;
        let done = db.writer().await.complete_journal().await.unwrap();
        assert_eq!(done.iter().map(|d| d.epoch).collect::<Vec<_>>(), [cut]);
        assert_eq!(open_rows(&db).await, [import]);
        assert_eq!(batch_rows(&db, cut).await, 0);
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
        let want = run.number(due);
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
            "INSERT INTO tags (name, value, created_at, kind, pk4, id4) \
             SELECT 'p', toString(number), number, 1, 'abcd', 'abcd' FROM numbers(301) \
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
                "INSERT INTO tags (name, value, created_at, kind, pk4, id4) VALUES ('p', '{i}', 1, 1, 'abcd', 'abcd')"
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

    // Property: the limit of 300 parts, as the threshold of the governor, is of a partition: with 160 parts of open and
    // 160 of restricted events in `tags` the next epoch writes its tags and marks no day, and the governor reads 160.
    // Source of truth: docs/spec/data.md#restricted-partition, and the parts that the test made.
    #[tokio::test]
    async fn locator_parts_are_of_a_partition() {
        let db = TempDb::without_fsync().await;
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES tags").execute().await.unwrap();
        ch.query(
            "INSERT INTO tags (name, value, created_at, kind, pk4, id4) \
             SELECT 'p', toString(number), number, if(number % 2 = 0, 1, 1059), 'abcd', 'abcd' FROM numbers(320) \
             SETTINGS max_block_size = 1, max_insert_block_size = 1, min_insert_block_size_rows = 1, \
             min_insert_block_size_bytes = 0",
        )
        .execute()
        .await
        .unwrap();
        let sizes = bigbrotr_store::disk::partitions(db.store()).await.unwrap();
        let sizes = sizes.iter().filter(|p| p.table == "tags");
        let sizes: Vec<_> = sizes.map(|p| (p.partition.as_str(), p.parts)).collect();
        assert_eq!(sizes, [("0", 160), ("1", 160)]);
        let relay = relays(&db, 1).await;
        let epoch = walk(1, &synthetic(30), &relay, 1_000);
        db.writer().await.commit(&epoch).await.unwrap();
        let written = ch_count(&db, "SELECT count() FROM tags WHERE name = 't'").await;
        assert_eq!(written, 10);
        let marked = bigbrotr_store::pg::rows::marked_day::list(db.postgres()).await;
        assert!(marked.unwrap().is_empty());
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
        let want = run.number(due);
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
            assert_eq!(ack.w_ms, w1, "{n}");
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1, "{n}");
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
            assert_eq!(ack.w_ms, w1 + 2, "{n}");
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 2, "{n}");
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

    // chain::months_together. Property: the one INSERT of `events` makes one part for each month, one after the other,
    // so a kill leaves the parts of some months and no sighting. After any of these cuts nothing is lost and nothing is
    // there twice, both when the epoch is sent again under its number (an answer that got lost) and when collect starts
    // again: the start writes the sightings of the bodies that landed, the relay serves every event again, and each
    // body keeps the insert day of its first row. Every invariant of `doctor` is 0. The cut is made by dropping the
    // parts of the months that did not land. Source of truth: the input list, compared by SQL with the rows FINAL;
    // docs/spec/data.md#events ("`ins` of a stored id").
    #[tokio::test]
    async fn months_together() {
        const MONTHS: usize = 4;
        const DAY_MS: i64 = 86_400_000;
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let cases: Vec<(usize, bool)> =
            (0..=MONTHS).flat_map(|n| [(n, false), (n, true)]).collect();
        // Each case has months of its own, and two days of its own; the tables hold the rows of the cases before it
        // too.
        let all = many_months(&db, cases.len() * MONTHS).await;
        for (c, (&(landed, restart), sent)) in cases.iter().zip(all.chunks(MONTHS)).enumerate() {
            let at = format!("{landed} months landed, restart: {restart}");
            let before = &all[..c * MONTHS];
            let with = |rows: &[(Event, u32)]| [before, rows].concat();
            let later = i64::try_from(c).unwrap() * 2 * DAY_MS;
            let day = SEAL_DAY + u16::try_from(c).unwrap() * 2;
            let number = u64::try_from(c).unwrap() * 2 + 1;
            // The epoch as `chain::run` seals it with every month hot: each copy in the open epoch.
            let epoch = |number: u64, recv0: i64, seal_ms: i64, w_ms: i64| {
                let mut epoch = testkit::epoch(number);
                for (i, (e, _)) in sent.iter().enumerate() {
                    let recv = recv0 + later + i64::try_from(i).unwrap();
                    epoch.push(known_copy(e, relay, recv), Seen::New);
                }
                testkit::seal(&mut epoch, seal_ms + later, w_ms + later);
                epoch
            };
            let first = epoch(number, RECV0, SEAL_MS, W_MS);
            db.revoke_insert("sightings").await;
            assert!(db.writer().await.commit(&first).await.is_err(), "{at}");
            db.grant_insert("sightings").await;
            assert_eq!(ids_of(&db, "events").await, sorted_ids(&with(sent)), "{at}");
            let (there, lost) = sent.split_at(landed);
            for (_, month) in lost {
                let drop = format!("ALTER TABLE events DROP PARTITION {month}");
                db.clickhouse().query(&drop).execute().await.unwrap();
            }
            assert_eq!(
                ids_of(&db, "events").await,
                sorted_ids(&with(there)),
                "{at}"
            );
            assert_eq!(ids_of(&db, "sightings").await, sorted_ids(before), "{at}");

            let mut w = db.writer().await;
            if restart {
                w.complete_journal().await.unwrap();
                let sighted = ids_of(&db, "sightings").await;
                assert_eq!(sighted, sorted_ids(&with(there)), "{at}");
                // A day later: no W covers the rows, so the relay serves each again.
                let second = epoch(number + 1, CLOCK0 - 1_000, CLOCK0, CLOCK0);
                w.commit(&second).await.unwrap();
            } else {
                w.commit(&first).await.unwrap();
            }
            let now = with(sent);
            for table in ["events", "sightings"] {
                assert_eq!(ids_of(&db, table).await, sorted_ids(&now), "{at} {table}");
                assert_eq!(by_kind(&db, table).await, kinds_of(&now), "{at} {table}");
            }
            for (rows, ins) in [(there, day), (lost, day + u16::from(restart))] {
                let ids: Vec<String> = rows.iter().map(|(e, _)| id_hex(e)).collect();
                let days: Vec<u16> = db
                    .clickhouse()
                    .query("SELECT DISTINCT ins FROM events FINAL WHERE has(?, hex(id))")
                    .bind(ids)
                    .fetch_all()
                    .await
                    .unwrap();
                let want: &[u16] = if rows.is_empty() { &[] } else { &[ins] };
                assert_eq!(days, want, "{at}");
            }
            assert_eq!(broken(&db).await, [], "{at}");
        }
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
        map.enter(
            &known_copy(&first, relays[0], RECV0),
            1,
            bigbrotr_store::dedupe::Hold::Arrival,
        );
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
                let want = run.number(due);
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
        let seen = map.enter(&a, 1, bigbrotr_store::dedupe::Hold::Arrival);
        assert!(matches!(seen, Seen::New), "{seen:?}");
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0);
        assert!(bytes.borrow().relays.contains_key(&r[0]));
        cold.set_hot(hot(Some(months[0])));
        let b = known_copy(&x, r[1], RECV0 + 1);
        let seen = map.enter(&b, 1, bigbrotr_store::dedupe::Hold::Arrival);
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
        let seen = map.enter(&a, 2, bigbrotr_store::dedupe::Hold::Arrival);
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
        let seen = map.enter(&b, 4, bigbrotr_store::dedupe::Hold::Arrival);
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
        let seen = map.enter(&a, 5, bigbrotr_store::dedupe::Hold::Arrival);
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0 + 4_000);
        cold.fill(&mut epoch, CLOCK0 + 4_000, false);
        testkit::seal(&mut epoch, CLOCK0 + 4_000, RECV0 + 5);
        w.commit(&epoch).await.unwrap();
        let mut epoch = testkit::epoch(6);
        cold.set_hot(hot(Some(months[2])));
        let b = known_copy(&z, r[1], RECV0 + 6);
        let seen = map.enter(&b, 6, bigbrotr_store::dedupe::Hold::Arrival);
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
            let seen = map.enter(&copy, n, bigbrotr_store::dedupe::Hold::Arrival);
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
        let seen = map.enter(&copy, number, bigbrotr_store::dedupe::Hold::Arrival);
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
