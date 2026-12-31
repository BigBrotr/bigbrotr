//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;
#[path = "../../replay/tests/common/rounds.rs"]
mod rounds;

use std::collections::HashSet;

use bigbrotr_core::permit::{Permit, Pool, PoolKind};
use bigbrotr_core::{Access, Event, KindRuns, RelayId, Window};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Ack, ReadingRows};

use chain_common::*;

mod chain {
    use futures_util::TryStreamExt as _;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::Duration;

    use bigbrotr_store::chain::{COLD_QUOTA_MAX, Item};
    use bigbrotr_store::dedupe::Recent;
    use bigbrotr_store::locator::Locator;
    use bigbrotr_store::ops::LOCATORS;
    use bigbrotr_store::writer::{ColdBytes, Hot, Most};
    use proptest::prelude::*;
    use proptest::test_runner::{Config, RngSeed, TestRunner};

    use super::*;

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
        /// `(id, relay, access)` of every announcement written through a `KnownId`.
        neg: HashSet<(String, u32, String)>,
        /// The announcements of ids that the map did not know: no row.
        unknown: usize,
        number: u64,
    }

    // Property: no copy is without its body, and one that was announced is written only through a `KnownId` that the
    // dedupe map gave. Over 50 random epochs (`rounds::rounds`) with a failure at a random step or none, each retried,
    // `copies_without_event` stays 0 after every failed and every acknowledged commit: with copies of new ids, of
    // ids that the map knows (the copy alone) and of stored ids that the map lost (the body again), from relays old
    // and new to the writer, and also when an id is announced in the epoch that brings its body. The `neg` rows of the
    // record are exactly the announcements of ids the map knew, by their access,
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
        let map = RefCell::new(Recent::default());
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
                        let seen = if lost { Seen::New } else { map.enter(&a, n) };
                        epoch.push(a, seen);
                    }
                }
                let window = Window { t_from: 0, t_to: 1 };
                epoch.push_reading(read(relays[last], window, i64::try_from(n).unwrap()));
                for &(i, r, auth) in &c.announced {
                    let Some(id) = map.known_id(&pool[i].id) else {
                        m.unknown += 1;
                        continue;
                    };
                    let relay = relays[r % relays.len()];
                    let access = if auth { Access::Auth } else { Access::Anon };
                    epoch.push_change(testkit::announced(id, 1_796_860_000_000), relay, access);
                    m.neg
                        .insert((id_hex(&pool[i]), relay.0, access.as_str().to_owned()));
                }
                testkit::seal(&mut epoch, SEAL_MS, W_MS);
                rt.block_on(async {
                    if let Some(f) = c.fault {
                        refuse(&db, STEPS[f]).await;
                        let failed = w.commit(&epoch).await;
                        assert_eq!(copies_without_event(&db).await, 0, "{c:?}: {failed:?}");
                        allow(&db, STEPS[f]).await;
                    }
                    w.commit(&epoch).await.unwrap();
                    assert_eq!(copies_without_event(&db).await, 0, "{c:?}");
                });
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
                        "SELECT hex(id), relay, toString(access) FROM presence_changes FINAL WHERE method = 'neg'",
                    )
                    .fetch_all::<(String, u32, String)>(),
            )
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(rows, m.neg);
    }

    /// The quota of one relay (docs/spec/flow.md#path, step 6).
    const RELAY_QUOTA: u64 = 32_000_000;

    /// Every partition of `events` and `presence_changes`: the two overflow partitions, then each month of 2020 to 2039
    /// (docs/spec/data.md#partitions).
    fn all_months() -> Vec<u32> {
        let months: Vec<u32> = [0, 1]
            .into_iter()
            .chain((2020..2040).flat_map(|y| (1..=12).map(move |m| y * 100 + m)))
            .collect();
        assert_eq!(months.len(), 242);
        months
    }

    /// The ids of the copies of `relay` in the record.
    async fn present(db: &TempDb, relay: RelayId) -> HashSet<String> {
        db.clickhouse()
            .query("SELECT DISTINCT hex(id) FROM presence_changes WHERE relay = ?")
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

    /// The reading `nth` of `relay`, which ended at `ended_ms`.
    fn ended(relay: RelayId, nth: i64, ended_ms: i64) -> Box<ReadingRows> {
        Box::new(testkit::heard(relay, STARTED_MS + nth, ended_ms))
    }

    /// The end of the reading `nth` of `relay` in the record; `None`: it is not there.
    async fn end_of(db: &TempDb, relay: RelayId, nth: i64) -> Option<i64> {
        db.clickhouse()
            .query(
                "SELECT toUnixTimestamp64Milli(ended_at) FROM readings FINAL \
                 WHERE relay = ? AND toUnixTimestamp64Milli(started_at) = ?",
            )
            .bind(relay.0)
            .bind(STARTED_MS + nth)
            .fetch_optional()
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
        let collect = |epoch: u64| (epoch, "live".to_owned());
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
        let takes = || run.gauge("bb_store_chain_seconds_count{lane=\"live\",step=\"open_epoch\"}");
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
        db.revoke_insert("presence_changes").await;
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
        db.grant_insert("presence_changes").await;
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
    // new copy keeps more than its content and less than its received size; a known copy keeps 48 B, its row.
    // A copy that comes while the epoch is in flight keeps its permit until the acknowledgement of the next epoch. A
    // cold copy outside the hold moves its bytes to the cold total and gives its permit back as the chain takes it.
    // Source of truth: `Pool::in_use` of the pool of the permits, the `batch` rows by SQL, the received sizes and the
    // contents, docs/spec/flow.md#permits (item 2: "about 48 B for a known copy ... the whole row for a new body until
    // its epoch is confirmed") and docs/spec/flow.md#cold-quota. Hostile: a cancelled try of the epoch. Race: copies
    // sent while the epoch is in flight. Restricted: a known copy, which keeps only its copy; a cold copy, which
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
        // Restricted: the copy of another relay, known by the map, keeps its row only.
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
            ch_count(&db, "SELECT count() FROM presence_changes FINAL").await,
            u64::try_from(sent + 2).unwrap()
        );
        assert_eq!(broken(&db).await, []);
    }

    // Property: an epoch of a lane is due the length of that lane after it opened, also after an epoch whose rows came
    // late, and it is not sealed before: a row sent 1 ms before the deadline is in that epoch. Source of truth: the
    // deadline that the chain asks of its clock, the `readings` rows read by SQL after each acknowledgement, and
    // docs/spec/flow.md#epoch-length (2 s live, 10 s bulk).
    #[tokio::test]
    async fn epoch_has_the_length_of_its_lane() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let writers = db.writers().await;
        for (first, w, length) in [(0, writers.live, 2_000), (10, writers.bulk, 10_000)] {
            let mut run = Run::of(&db, w, CLOCK0, COLD_QUOTA_MAX, Hot::Every).await;
            let mut due = run.deadline().await;
            assert_eq!(due, CLOCK0 + length);
            for nth in first..first + 3 {
                run.clock.set(due - 1);
                run.send(Item::Reading(ended(relay, nth, due - 1))).await;
                run.epoch_at(due).await;
                assert_eq!(end_of(&db, relay, nth).await, Some(due - 1));
                let next = run.deadline().await;
                assert_eq!(next - due, length);
                due = next;
            }
            run.stop().await;
        }
    }

    // Property: a locator insert is a step of its epoch as `events` is: one that the engine refuses keeps the epoch open,
    // and a retry sends it again; one into a partition of more than 300 parts, which the engine delays, is
    // waited for. The acknowledged epoch has a row in each locator for each of its bodies. The writer runs as the user
    // `collect`, with its grants. Source of truth: the parts the test made (one per insert block while merges stop), the
    // table settings that delay an insert, and the rows read by SQL.
    #[tokio::test]
    async fn an_epoch_waits_for_each_locator() {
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
        ch.query(
            "ALTER TABLE tags MODIFY SETTING parts_to_delay_insert = 1, parts_to_throw_insert = 1000000, \
             max_delay_to_insert = 3, min_delay_to_insert_ms = 3000",
        )
        .execute()
        .await
        .unwrap();
        let relay = relays(&db, 1).await;
        let epoch = walk(1, &synthetic(30), &relay, 1_000);
        let mut w = db.writer().await;
        let rows = async || {
            let mut rows = Vec::new();
            for table in LOCATORS {
                let sql = match table {
                    Locator::Tags => "SELECT countIf(name = 't') FROM tags".to_owned(),
                    other => format!("SELECT count() FROM {}", other.as_str()),
                };
                rows.push(ch_count(&db, &sql).await);
            }
            rows
        };
        // `tags` comes last: a commit that it alone refuses is no acknowledgement either, and the last one waits for it.
        let refused = ["id_index", "by_time", "by_author", "tags"];
        for table in refused {
            db.revoke_insert(table).await;
        }
        for table in refused {
            assert!(w.commit(&epoch).await.is_err());
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
            db.grant_insert(table).await;
        }
        let ack = w.commit(&epoch).await.unwrap();
        assert!(ack.locators_ms >= 3_000, "{ack:?}");
        assert_eq!(rows().await, [30, 10, 30, 30]);
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 30);
    }

    // Property: the threshold of the governor is of a partition: with 160 parts of open and 160 of restricted events in
    // `tags` and in `id_index` it reads 160.
    // Source of truth: docs/spec/data.md#restricted-partition, and the parts that the test made.
    #[tokio::test]
    async fn locator_parts_are_of_a_partition() {
        let db = TempDb::without_fsync().await;
        let ch = db.clickhouse();
        for (table, columns, row) in [
            (
                "tags",
                "name, value, created_at, kind, pk4, id4",
                "'p', toString(number), number, if(number % 2 = 0, 1, 1059), 'abcd', 'abcd'",
            ),
            (
                "id_index",
                "id8, created_at, kind, pk4",
                "toString(number), number, if(number % 2 = 0, 1, 1059), 'abcd'",
            ),
        ] {
            for sql in [
                format!("SYSTEM STOP MERGES {table}"),
                format!(
                    "INSERT INTO {table} ({columns}) SELECT {row} FROM numbers(320) \
                     SETTINGS max_block_size = 1, max_insert_block_size = 1, min_insert_block_size_rows = 1, \
                     min_insert_block_size_bytes = 0"
                ),
            ] {
                ch.query(&sql).execute().await.unwrap();
            }
            let sizes = bigbrotr_store::disk::partitions(db.store()).await.unwrap();
            let sizes = sizes.iter().filter(|p| p.table == table);
            let sizes: Vec<_> = sizes.map(|p| (p.partition.as_str(), p.parts)).collect();
            assert_eq!(sizes, [("0", 160), ("1", 160)], "{table}");
        }
    }

    // Property: one relay that serves events of 242 months (the two overflow partitions included) fills cold
    // buffers of the 240 months that are not hot: its cold bytes, published at each row, reach 32 MB at the row that
    // crosses it, so a producer that stops there holds at most 32 MB and one row; they are at least the content of its
    // cold rows. No buffer goes out before 300 s; then each epoch writes 4 cold parts, the oldest first. After
    // each acknowledgement the time that `Writer::cold` gives for the relay is that of its oldest row not in the record,
    // and the reading of live, sent again as it goes on, reaches up to that row and no further. So after a crash in the
    // middle of an epoch each row missing from the record was received after the end of the reading; a restart that
    // serves the relay again from there leaves each row once and no invariant broken. Source of truth: the rows and the
    // readings that the test sent, the parts and the rows read by SQL, docs/spec/flow.md#epoch ("Hot and cold months").
    #[tokio::test]
    async fn a_reading_speaks_for_no_row_that_a_crash_takes() {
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
        // (event, receive time, month)
        let mut sent: Vec<(Event, i64, u32)> = Vec::new();
        // Up to when live heard the relay, as each row of its reading says.
        let mut ends = Vec::new();
        let mut before = 0;
        loop {
            let n = sent.len();
            let e = month_event(&base, starts[n % 242], n, 16_000);
            let recv = RECV0 + i64::try_from(n).unwrap();
            run.send(Item::Copy(known_copy(&e, relay, recv), Seen::New, permit()))
                .await;
            sent.push((e, recv, months[n % 242]));
            if n.is_multiple_of(7) {
                run.send(Item::Reading(ended(relay, 0, recv))).await;
                ends.push(recv);
            }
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

        // The receive time of the oldest row that the record lacks.
        let check = async |run: &Run| {
            let present = present(&db, relay).await;
            let absent = sent.iter().filter(|s| !present.contains(&id_hex(&s.0)));
            let oldest = absent.map(|s| s.1).min().unwrap();
            assert_eq!(run.pinned(relay), Some(oldest));
            let heard = ends.iter().copied().filter(|&end| end < oldest).max();
            assert_eq!(end_of(&db, relay, 0).await, heard);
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
        assert_eq!(check(&run).await, cold[0].1);
        // 300 s later every buffer is due: 4 parts per epoch, the oldest first (all came at one time: by month).
        let mut at = CLOCK0 + 300_000;
        for k in 0..10 {
            run.epoch_at(at).await;
            let parts: Vec<String> = new_parts(&db, &mut seen).await.into_iter().collect();
            assert_eq!(parts, cold_months[4 * k..4 * k + 4], "epoch {k}");
            check(&run).await;
            at = run.deadline().await;
        }

        // The crash: the next epoch writes its ClickHouse rows, and its transaction is refused until the chain dies.
        db.refuse_insert_postgres("batch").await;
        let due = run.deadline().await;
        run.clock.set(due);
        while new_parts(&db, &mut seen).await.is_empty() {}
        run.crash().await;
        db.allow_insert_postgres("batch").await;
        let heard = end_of(&db, relay, 0).await.unwrap();
        let kept = present(&db, relay).await;
        assert!(kept.len() < sent.len());
        for (e, recv, _) in &sent {
            assert!(
                kept.contains(&id_hex(e)) || *recv > heard,
                "the row at {recv} is lost, and the reading says that it was heard up to {heard}"
            );
        }

        // The restart serves the relay again from there; the clean stop writes every cold row.
        let run = Run::start(&db, CLOCK0 + 3_600_000, COLD_QUOTA_MAX).await;
        for (e, recv, _) in sent.iter().filter(|s| s.1 > heard) {
            run.send(Item::Copy(known_copy(e, relay, *recv), Seen::New, permit()))
                .await;
        }
        run.send(Item::Watermark(w_ms)).await;
        run.stop().await;
        let n = u64::try_from(sent.len()).unwrap();
        assert_eq!(present(&db, relay).await.len(), sent.len());
        assert_eq!(
            ch_count(&db, "SELECT count() FROM presence_changes FINAL").await,
            n
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, n);
        assert_eq!(broken(&db).await, []);
    }

    // Property: `Writer::cold` gives for each relay with cold rows the receive time of the oldest one, as the last
    // acknowledged epoch left it: two relays whose rows of old months wait (one with an older row that came later) have an
    // entry, a third with rows of a hot month only has none; the value changes with an acknowledgement alone, never
    // while the epoch is in flight, and the entry goes with the epoch that writes the rows. The cold bytes of a relay show
    // at once. Collect takes a row of a relay with no entry, or of before its time, for written, so each such row is in
    // the record. Source of truth: the receive times that the test sent, the rows by SQL.
    #[tokio::test]
    async fn cold_rows_are_published_with_their_epoch() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let (a, b, c) = (r[0], r[1], r[2]);
        let starts = month_starts(&db, &[202_305, 202_103, 202_612]).await;
        let base = synthetic(1).remove(0);
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        // The rows sent: id, relay, receive time.
        type Sent = Vec<(String, RelayId, i64)>;
        let mut sent = Sent::new();
        let send = async |run: &Run, sent: &mut Sent, relay, start, recv| {
            let e = month_event(&base, start, sent.len(), 100);
            sent.push((id_hex(&e), relay, recv));
            let copy = Item::Copy(known_copy(&e, relay, recv), Seen::New, permit());
            run.send(copy).await;
        };
        let published = async |run: &Run, sent: &Sent| {
            let pinned: BTreeMap<_, _> = run.cold.borrow().pinned.clone().into_iter().collect();
            for (id, relay, recv) in sent {
                let is_written = pinned.get(relay).is_none_or(|p| p > recv);
                let is_there = present(&db, *relay).await.contains(id);
                assert!(is_there || !is_written, "{relay:?} {recv}: {pinned:?}");
            }
            pinned
        };
        for (relay, start, recv) in [
            (a, starts[0], RECV0 + 30),
            (a, starts[0], RECV0 + 10),
            (b, starts[1], RECV0 + 20),
            (c, starts[2], RECV0 + 5),
        ] {
            send(&run, &mut sent, relay, start, recv).await;
        }
        run.settle().await;
        let bytes = run.cold.borrow().relays.clone();
        assert_eq!(bytes.into_keys().collect::<BTreeSet<_>>(), [a, b].into());
        assert!(run.cold.borrow().pinned.is_empty());

        // The first epoch is in flight: its transaction waits for `batch`.
        hold_batch(&db).await;
        let due = run.deadline().await;
        run.clock.set(due);
        batch_waiter(&db, None).await;
        assert!(run.cold.borrow().pinned.is_empty());
        db.postgres().batch_execute("COMMIT").await.unwrap();
        let want = run.number(due);
        ack_of(&mut run, want).await;
        let two = BTreeMap::from([(a, RECV0 + 10), (b, RECV0 + 20)]);
        assert_eq!(published(&run, &sent).await, two);

        // An older row of b comes later, in another cold month.
        send(&run, &mut sent, b, starts[0], RECV0 + 1).await;
        run.settle().await;
        assert_eq!(run.pinned(b), Some(RECV0 + 20));
        run.epoch().await;
        let two = BTreeMap::from([(a, RECV0 + 10), (b, RECV0 + 1)]);
        assert_eq!(published(&run, &sent).await, two);

        // 300 s later the cold rows are written and acknowledged.
        run.epoch_at(CLOCK0 + 300_000).await;
        assert_eq!(published(&run, &sent).await, BTreeMap::new());
        assert_eq!(run.cold.borrow().total, 0);
        run.stop().await;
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
    // all 242) stops no chain: the epoch is acknowledged at once with W, each event and each copy is stored once,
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
            for table in ["events", "presence_changes"] {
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
                        "SELECT count() FROM presence_changes FINAL WHERE relay != {} OR method != 'req'",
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
                        "SELECT count() FROM presence_changes FINAL WHERE relay = {}",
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
    // so a kill leaves the parts of some months and no copy. After any of these cuts nothing is lost and nothing is
    // there twice, both when the epoch is sent again under its number (an answer that got lost) and when collect starts
    // again: the start writes the copies of the bodies that landed, the relay serves every event again, and each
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
            // The epoch as the chain seals it with every month hot: each copy in the open epoch.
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
            db.revoke_insert("presence_changes").await;
            assert!(db.writer().await.commit(&first).await.is_err(), "{at}");
            db.grant_insert("presence_changes").await;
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
            assert_eq!(
                ids_of(&db, "presence_changes").await,
                sorted_ids(before),
                "{at}"
            );

            let mut w = db.writer().await;
            if restart {
                w.complete_journal().await.unwrap();
                let copies = ids_of(&db, "presence_changes").await;
                assert_eq!(copies, sorted_ids(&with(there)), "{at}");
                // A day later: no W covers the rows, so the relay serves each again.
                let second = epoch(number + 1, CLOCK0 - 1_000, CLOCK0, CLOCK0);
                w.commit(&second).await.unwrap();
            } else {
                w.commit(&first).await.unwrap();
            }
            let now = with(sent);
            for table in ["events", "presence_changes"] {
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
    // also one that would fit once parts went out; so does an announced copy, which has no permit. While it holds, each
    // epoch writes 4 cold parts without the 300 s wait, oldest first, and the permits of the rows of those parts stay
    // taken while it waits at its `batch` row and return with its acknowledgement; the hold ends once the total is
    // below 3/4 of the quota, and then no buffer goes out before its wait, and a row of a part not yet written keeps
    // its permit until its write. The published bytes of the relays add up to the total, the kept permits and the
    // announced copy; `bb_store_cold_bytes` shows the total. Source of truth: the quota, `Pool::in_use` of the pool of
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
        // An announced copy of the first body, which waits in the buffer of the first month.
        let first = first.unwrap();
        let mut map = Recent::default();
        map.enter(&known_copy(&first, relays[0], RECV0), 1);
        let before = run.cold.borrow().clone();
        run.send(Item::Change(
            testkit::announced(
                map.known_id(&first.id).unwrap(),
                RECV0 + i64::try_from(n.get()).unwrap(),
            ),
            relays[2],
            Access::Anon,
        ))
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

    // Property: no epoch has more rows than its lane may have and one cold month more, whoever brings them: the ids of one
    // old month, those of many whose buffers are full together, those of more old months than an epoch takes parts of, with
    // room in the cold quota and with none, also at the close, where every buffer goes out; and each id is written once.
    // While an epoch is in flight the chain takes no more rows with nothing behind them than two epochs have: no permit and
    // no quota counts them. Hostile: a set of any size, as a relay that lists what other relays gave decides it. Source of
    // truth: `rows` of `batch`, the ids sent here, and docs/spec/flow.md#epoch; the bound is made small, 700 rows for the
    // lane of history.
    #[tokio::test]
    async fn no_epoch_is_above_its_bound() {
        const MOST: Most = Most {
            bytes: 1 << 40,
            rows: 800,
            cold: 100,
        };
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let (mut n, mut batches) = (0, 0);
        for (months, each, quota) in [
            (1, 3_000, COLD_QUOTA_MAX),
            // Each month has a buffer that is full, so all of them go out with one epoch.
            (20, 150, COLD_QUOTA_MAX),
            (60, 50, COLD_QUOTA_MAX),
            (30, 40, 0),
        ] {
            let case = format!("{months} months, quota {quota}");
            let w = db.writers().await.bulk;
            let run = Run::with_most(&db, w, CLOCK0, quota, Hot::Recent, MOST).await;
            let id = |n: u64| {
                // 31 days apart: each in a month of its own.
                let at = 1_609_459_200 + n % months * 31 * 86_400;
                Item::Change(
                    testkit::announced(testkit::known_id(n, at), RECV0),
                    relay,
                    Access::Anon,
                )
            };
            let last = n + months * each;
            hold_batch(&db).await;
            let (first, mut waits) = (n, false);
            while n < last && !waits {
                waits = true;
                // The chain is in the runtime of this test, so it takes what it may in these turns.
                for _ in 0..1_000 {
                    if run.tx.try_send(id(n)).is_ok() {
                        (n, waits) = (n + 1, false);
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                if waits && n - first < 100 {
                    // Not yet: the first epoch is on its way to its `batch` row.
                    batch_waiter(&db, None).await;
                    waits = false;
                }
            }
            if quota == 0 || months == 1 {
                let taken = n - first;
                assert!(taken < last - first && taken < 1_700, "{case}: {taken}");
            }
            db.postgres().batch_execute("COMMIT").await.unwrap();
            for n in std::mem::replace(&mut n, last)..last {
                run.send(id(n)).await;
            }
            run.stop().await;
            let of = "SELECT count(*), max(rows)::bigint, sum(rows)::bigint FROM batch";
            let row = db.postgres().query_one(of, &[]).await.unwrap();
            let (epochs, largest, all): (i64, i64, i64) = (row.get(0), row.get(1), row.get(2));
            assert!(largest <= 800, "{case}: {largest}");
            let least = i64::try_from(months * each / 800).unwrap();
            assert!(epochs - batches >= least, "{case}: {epochs}");
            assert_eq!(all, i64::try_from(n).unwrap(), "{case}");
            batches = epochs;
        }
        let ids = "SELECT uniqExact(id) FROM presence_changes";
        assert_eq!(ch_count(&db, ids).await, n);
    }

    // Property: a kill between two parts of the ids of one reading loses what no epoch acknowledged and nothing else. No
    // reading is there, so nothing says that anybody looked; the ids of the first part are known copies of the relay; and
    // when the next reading hands all of them, each has one row. Source of truth: the rows by SQL, the numbers sent here.
    #[tokio::test]
    async fn a_kill_between_two_parts_of_a_reading_says_nothing() {
        const T: u64 = 1_796_700_000;
        let window = Window {
            t_from: T,
            t_to: T + 3_000,
        };
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let bulk = async |at| {
            let w = db.writers().await.bulk;
            Run::of(&db, w, at, COLD_QUOTA_MAX, Hot::Recent).await
        };
        let part = async |run: &Run, of: std::ops::Range<u64>| {
            for n in of {
                run.send(Item::Change(
                    testkit::announced(testkit::known_id(n, T + n), RECV0),
                    relay,
                    Access::Anon,
                ))
                .await;
            }
        };
        let stored = async || {
            let above = (window.t_to, bigbrotr_core::EventId([0; 32]));
            let known = bigbrotr_store::presence::copies(
                db.store(),
                relay,
                window.t_from,
                above,
                &KindRuns::all(),
            );
            let known: Vec<_> = known.try_collect().await.unwrap();
            let readings = ch_count(&db, "SELECT count() FROM readings FINAL").await;
            (known.len(), readings)
        };

        let mut run = bulk(CLOCK0).await;
        part(&run, 0..1_000).await;
        run.epoch().await;
        part(&run, 1_000..2_000).await;
        run.settle().await;
        run.crash().await;
        assert_eq!(stored().await, (1_000, 0));

        let run = bulk(CLOCK0 + 60_000).await;
        part(&run, 0..3_000).await;
        let done = Item::Reading(Box::new(read(relay, window, 0)));
        run.send(done).await;
        run.stop().await;
        assert_eq!(stored().await, (3_000, 1));
    }

    // Property: a cold month goes out at 8,192 rows or 300 s after its first row, and not 1 ms before; at most 4 a
    // epoch, the one that waited longest first. The rows of a month past the 8,192 go out with them and take nothing of
    // the cold quota. A reading waits while the relay has a cold row received before its end, and lands in the epoch that writes those rows; one of a relay without such rows goes at
    // once. A crash before that leaves no reading. The same over random epochs: `random_epochs`, a test of its own so the
    // two run side by side. Source of truth: the rows the test sent, the rows read by SQL, and the invariants of
    // `bigbrotr doctor`.
    #[tokio::test]
    async fn cold_flush_and_the_order_of_a_reading() {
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

        // 8,192 rows: 8,191 wait, the next one sends the month, with the 500 after it.
        for _ in 0..8_191 {
            run.send(f.copy(r[0], 202_305, 10).0).await;
        }
        run.epoch().await;
        assert!(new_parts(&db, &mut seen).await.is_empty());
        run.send(f.copy(r[0], 202_305, 10).0).await;
        run.settle().await;
        let of_month = run.cold.borrow().total;
        for _ in 0..500 {
            run.send(f.copy(r[0], 202_305, 10).0).await;
        }
        run.settle().await;
        assert_eq!(run.cold.borrow().total, of_month);
        run.epoch().await;
        assert_eq!(run.cold.borrow().total, 0);
        assert_eq!(
            new_parts(&db, &mut seen).await,
            BTreeSet::from(["202305".to_owned()])
        );
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM presence_changes WHERE created_at < 1700000000"
            )
            .await,
            8_692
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

        // r[2]: three cold rows, then a reading that ended after them. r[3]: a reading with no cold row. r[4]: a cold row
        // received after the end of its reading comes before it.
        let mut held = Vec::new();
        for _ in 0..3 {
            let (item, at) = f.copy(r[2], 202_212, 10);
            held.push(at);
            run.send(item).await;
        }
        let end = f.recv + 1;
        f.recv = end + 1;
        let (late, late_at) = f.copy(r[4], 202_212, 10);
        run.send(late).await;
        for relay in [r[2], r[3], r[4]] {
            run.send(Item::Reading(ended(relay, 0, end))).await;
        }
        run.send(Item::Watermark(f.recv + 1)).await;
        run.epoch().await;
        assert_eq!(end_of(&db, r[2], 0).await, None);
        assert_eq!(run.pinned(r[2]), Some(held[0]));
        for relay in [r[3], r[4]] {
            assert_eq!(end_of(&db, relay, 0).await, Some(end));
        }
        assert_eq!(run.pinned(r[4]), Some(late_at));
        let at = run.clock.now() + 300_000;
        run.epoch_at(at).await;
        assert_eq!(end_of(&db, r[2], 0).await, Some(end));
        assert_eq!(present(&db, r[2]).await.len(), 3);
        assert_eq!((run.pinned(r[2]), run.pinned(r[4])), (None, None));

        // The crash while a reading waits: nobody can say that the relay was read.
        let (item, at) = f.copy(r[2], 202_212, 10);
        run.send(item).await;
        run.send(Item::Reading(ended(r[2], 1, at + 5))).await;
        run.send(Item::Watermark(at + 10)).await;
        run.epoch().await;
        assert_eq!(run.pinned(r[2]), Some(at));
        run.crash().await;
        assert_eq!(end_of(&db, r[2], 1).await, None);
        let invariants = invariants(&db).await;
        assert!(
            invariants.contains(&("readings_beyond_data", 0)),
            "{invariants:?}"
        );
    }

    // Property: a month that is hot for only part of an epoch leaves no copy in the record without its body. The
    // body of an event waits in the buffer of its cold month; the month turns hot, a known copy and a `neg`
    // announcement of the event go into the open epoch, and the month turns cold before the seal: the epoch that holds
    // the two copies holds the body. The same holds when the month turns hot while the epoch before is sealed and
    // its transaction is refused; and after a kill right after the month turned hot, which takes the body, no reading
    // speaks for its time, so a restart that reads it again writes the event once. The writer runs as the user `collect`, with its grants. Source of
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
        let mut map = Recent::default();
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
        // The clock is in the month of the event, then back.
        let hot = |m: usize| second_ms(starts[m]);
        let b = known_copy(&x, r[1], RECV0 + 1);
        let seen = map.enter(&b, 1);
        assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
        cold.copy(&mut epoch, b, seen, permit(), hot(0));
        // The buffer left with the copy, and its bytes with it.
        assert_eq!(*bytes.borrow(), ColdBytes::default());
        let known = map.known_id(&x.id).unwrap();
        let c = testkit::announced(known, RECV0 + 2);
        cold.change(&mut epoch, c, r[2], Access::Anon, hot(0));
        cold.fill(&mut epoch, CLOCK0, false);
        testkit::seal(&mut epoch, CLOCK0, RECV0 + 2);
        w.commit(&epoch).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (
                of(&db, &x, "events").await,
                of(&db, &x, "presence_changes").await
            ),
            (1, 3)
        );

        // The month turns hot and cold again while the epoch before is sealed and its transaction refused.
        let y = month_event(&base, starts[1], 1, 40);
        let mut epoch = testkit::epoch(2);
        let a = known_copy(&y, r[0], RECV0 + 3);
        let seen = map.enter(&a, 2);
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0);
        cold.fill(&mut epoch, CLOCK0, false);
        testkit::seal(&mut epoch, CLOCK0, RECV0 + 3);
        w.commit(&epoch).await.unwrap();
        let mut sealed = testkit::epoch(3);
        cold.fill(&mut sealed, CLOCK0 + 2_000, false);
        testkit::seal(&mut sealed, CLOCK0 + 2_000, RECV0 + 3);
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&sealed).await.is_err());
        let mut epoch = testkit::epoch(4);
        let b = known_copy(&y, r[1], RECV0 + 4);
        let seen = map.enter(&b, 4);
        assert!(matches!(seen, Seen::Known { .. }), "{seen:?}");
        cold.copy(&mut epoch, b, seen, permit(), hot(1));
        db.allow_insert_postgres("batch").await;
        w.commit(&sealed).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(of(&db, &y, "presence_changes").await, 0);
        cold.fill(&mut epoch, CLOCK0 + 4_000, false);
        testkit::seal(&mut epoch, CLOCK0 + 4_000, RECV0 + 4);
        w.commit(&epoch).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (
                of(&db, &y, "events").await,
                of(&db, &y, "presence_changes").await
            ),
            (1, 2)
        );

        // The kill right after the month turned hot: the open epoch is lost, and with it the body and the reading.
        let z = month_event(&base, starts[2], 2, 40);
        let mut epoch = testkit::epoch(5);
        let a = known_copy(&z, r[0], RECV0 + 5);
        let seen = map.enter(&a, 5);
        cold.copy(&mut epoch, a, seen, permit(), CLOCK0 + 4_000);
        cold.reading(&mut epoch, *ended(r[0], 0, RECV0 + 5));
        cold.fill(&mut epoch, CLOCK0 + 4_000, false);
        testkit::seal(&mut epoch, CLOCK0 + 4_000, RECV0 + 5);
        w.commit(&epoch).await.unwrap();
        let mut epoch = testkit::epoch(6);
        let b = known_copy(&z, r[1], RECV0 + 6);
        let seen = map.enter(&b, 6);
        cold.copy(&mut epoch, b, seen, permit(), hot(2));
        drop((w, cold, epoch, map));
        assert_eq!(broken(&db).await, []);
        assert_eq!(of(&db, &z, "presence_changes").await, 0);
        assert_eq!(end_of(&db, r[0], 0).await, None);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut epoch = testkit::epoch(6);
        cold.copy(
            &mut epoch,
            known_copy(&z, r[0], RECV0 + 5),
            Seen::New,
            permit(),
            CLOCK0 + 6_000,
        );
        cold.reading(&mut epoch, *ended(r[0], 0, RECV0 + 5));
        cold.fill(&mut epoch, CLOCK0 + 6_000, true);
        testkit::seal(&mut epoch, CLOCK0 + 6_000, RECV0 + 6);
        w.commit(&epoch).await.unwrap();
        assert_eq!(broken(&db).await, []);
        assert_eq!(
            (
                of(&db, &z, "events").await,
                of(&db, &z, "presence_changes").await
            ),
            (1, 1)
        );
        assert_eq!(end_of(&db, r[0], 0).await, Some(RECV0 + 5));
    }
}
