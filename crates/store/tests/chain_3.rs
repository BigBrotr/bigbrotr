//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::collections::HashMap;

use bigbrotr_core::session::Status;
use bigbrotr_core::{Event, Level, RelayId, SessionId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Ack, Change, CursorMove, Epoch, Stream};

use chain_common::*;

mod chain {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    use super::*;

    // The v0.3 chain (#619): hosts and checks in step 1 and 3, by_time and by_author beside the other locators,
    // samples beside the final rows, and the repeated rows of an epoch in its transaction.

    use bigbrotr_core::doc::CheckStatus;
    use bigbrotr_store::pg::rows::marked_day::{self as marks, Locator as Loc};
    use bigbrotr_store::writer::{CheckKind, CheckRow, Claim, Refused, SampleOutcome, SampleRow};

    /// The steps of the v0.3 chain, by the table each one inserts into, in order; `batch` is the transaction.
    const V03_STEPS: [&str; 12] = [
        "hosts",
        "relays",
        "events",
        "sightings",
        "checks",
        "id_index",
        "tags",
        "by_time",
        "by_author",
        "sessions",
        "samples",
        "batch",
    ];

    /// The tables of the v0.3 chain in ClickHouse.
    const V03_TABLES: [&str; 11] = [
        "hosts",
        "relays",
        "events",
        "sightings",
        "checks",
        "id_index",
        "tags",
        "by_time",
        "by_author",
        "sessions",
        "samples",
    ];

    /// The host of each relay, from the registry.
    async fn hosts_of(db: &TempDb, relays: &[RelayId]) -> Vec<u32> {
        let mut out = Vec::new();
        for r in relays {
            let host: i32 = db
                .postgres()
                .query_one(
                    "SELECT host FROM relay WHERE id = $1",
                    &[&i32::try_from(r.0).unwrap()],
                )
                .await
                .unwrap()
                .get(0);
            out.push(u32::try_from(host).unwrap());
        }
        out
    }

    /// A `live` row of collect for `relay` on `host`.
    fn collect_check(host: u32, relay: RelayId, at_ms: i64) -> CheckRow {
        let mut c = CheckRow::new(CheckKind::Live, host, relay.0, at_ms, CheckStatus::Ok);
        c.method = 128;
        c.events = Some(3);
        c.last_at_ms = Some(at_ms + 999);
        c
    }

    fn sample(
        relay: RelayId,
        session: u64,
        e: &Event,
        claim: Claim,
        outcome: SampleOutcome,
    ) -> SampleRow {
        SampleRow {
            relay,
            session: SessionId(session),
            id: e.id,
            created_at: e.created_at,
            kind: e.kind,
            claim,
            outcome,
            asked_at_ms: 1_796_860_600_000,
        }
    }

    /// `walk` with two `checks` rows of collect per relay (the same row twice: a plain `MergeTree` keeps both) and
    /// two samples of each final row.
    fn walk_v03(
        number: u64,
        events: &[Event],
        relays: &[RelayId],
        hosts: &[u32],
        first_session: u64,
    ) -> Epoch {
        let mut epoch = testkit::epoch(number);
        for (i, e) in events.iter().enumerate() {
            for (k, &r) in relays.iter().enumerate() {
                let recv = 1_796_860_000_000 + i64::try_from(i * 10 + k).unwrap();
                epoch.push(copy(e, r, recv), Seen::New);
            }
        }
        let t_from = events.iter().map(|e| e.created_at).min().unwrap_or(0);
        let t_to = events.iter().map(|e| e.created_at).max().unwrap_or(0) + 1;
        for (k, (&r, &host)) in relays.iter().zip(hosts).enumerate() {
            let id = first_session + u64::try_from(k).unwrap();
            epoch.push_session(session(id, r, t_from, t_to, Status::Ok));
            epoch
                .push_sample(sample(
                    r,
                    id,
                    &events[0],
                    Claim::Known,
                    SampleOutcome::Served,
                ))
                .unwrap();
            epoch
                .push_sample(sample(
                    r,
                    id,
                    &events[1],
                    Claim::Elsewhere,
                    SampleOutcome::NotCheckable,
                ))
                .unwrap();
            let at = 1_796_860_100_000 + i64::try_from(k).unwrap();
            epoch.push_check(collect_check(host, r, at)).unwrap();
            epoch.push_check(collect_check(host, r, at)).unwrap();
            epoch.push_cursor(CursorMove {
                relay: r,
                stream: Stream::History,
                pos: Change::Set(i64::try_from(t_from).unwrap()),
                pinned: Change::Keep,
                wanted: Vec::new(),
            });
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        epoch
    }

    /// The record of the v0.3 tables: every row after the merge, `checks` row for row (a plain `MergeTree`), the
    /// `batch` rows and the cursors; and the rows of every table before any merge.
    async fn dump_v03(db: &TempDb) -> Vec<(String, Vec<u8>)> {
        let mut out = dump(db).await;
        for (table, sql) in [
            ("hosts", "SELECT * FROM hosts FINAL ORDER BY ALL"),
            ("checks", "SELECT * FROM checks ORDER BY ALL"),
            ("by_time", "SELECT * FROM by_time FINAL ORDER BY ALL"),
            ("by_author", "SELECT * FROM by_author FINAL ORDER BY ALL"),
            ("samples", "SELECT * FROM samples FINAL ORDER BY ALL"),
        ] {
            let text = db
                .clickhouse()
                .query(sql)
                .fetch_bytes("TSV")
                .unwrap()
                .collect()
                .await
                .unwrap();
            out.push((table.to_owned(), text.to_vec()));
        }
        for table in V03_TABLES {
            let n = ch_count(db, &format!("SELECT count() FROM {table}")).await;
            out.push((format!("{table} rows"), n.to_string().into_bytes()));
        }
        out
    }

    // Property: a commit stopped at any step of the v0.3 chain (the right to insert into the table of that step
    // revoked for real, or the `batch` insert refused) acknowledges nothing: no `batch` row, so W does not move, no
    // cursor, no sighting without its body. After the grant, the same epoch leaves the record of a run with no fault,
    // `checks` row for row and every table with the rows of one insert: a step that the engine acknowledged is not
    // sent again. Source of truth: a database that ran the epoch with no fault, and the invariant queries of
    // docs/spec/data.md#write-chain.
    #[tokio::test]
    async fn failure_at_each_step_acknowledges_nothing() {
        let events = synthetic(40);
        let want = {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 3).await;
            let hosts = hosts_of(&db, &relays).await;
            let ack = db
                .writer()
                .await
                .commit(&walk_v03(1, &events, &relays, &hosts, 1_000))
                .await
                .unwrap();
            assert_eq!(ack.rows, 40 + 40 * 3 + 3 + 3 * 2 + 3 * 2);
            dump_v03(&db).await
        };
        for step in V03_STEPS {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 3).await;
            let hosts = hosts_of(&db, &relays).await;
            let epoch = walk_v03(1, &events, &relays, &hosts, 1_000);
            let mut w = db.writer().await;
            refuse(&db, step).await;
            assert!(w.commit(&epoch).await.is_err(), "{step}: commit passed");
            assert_eq!(
                pg_count(&db, "SELECT count(*) FROM batch").await,
                0,
                "{step}: W moved"
            );
            assert_eq!(
                pg_count(&db, "SELECT count(*) FROM cursor").await,
                0,
                "{step}"
            );
            assert_eq!(sightings_without_event(&db).await, 0, "{step}");
            allow(&db, step).await;
            let ack = w.commit(&epoch).await.unwrap();
            assert_eq!((ack.epoch, ack.w_ms), (1, W_MS), "{step}");
            assert_eq!(dump_v03(&db).await, want, "{step}");
        }
    }

    // Property: a sample goes only beside the final row of its session on its relay: none before any row of the
    // session, none beside its open row, none for the session of another relay. A step 4 that fails whole (both
    // tables refused) leaves neither the final row nor a sample, and the retry writes both; a step 4 with one table
    // refused is not acknowledged, and the retry writes the other table's rows once. Source of truth:
    // docs/spec/data.md#samples and the rows read by SQL.
    //
    // Known gap, #1779: with one table refused, the rows of the other table are stored before the retry, and a kill
    // there leaves them. The two arms marked #1779 assert what the writer does now, not a property and not the spec:
    // docs/spec/flow.md#epoch step 4 forbids a sample before its final row, and docs/spec/data.md#samples forbids a
    // final status without its rows. The fix of #1779 changes those two arms.
    #[tokio::test]
    async fn samples_with_final_row() {
        let events = synthetic(4);
        let r = [RelayId(1), RelayId(2)];
        let mut e = testkit::epoch(1);
        let s = |relay| {
            sample(
                relay,
                7,
                &events[0],
                Claim::Announced,
                SampleOutcome::NotServed,
            )
        };
        assert_eq!(
            e.push_sample(s(r[0])),
            Err(Refused::NoFinalRow { session: 7 })
        );
        e.push_session(session(7, r[0], 0, 1, Status::Open));
        assert_eq!(
            e.push_sample(s(r[0])),
            Err(Refused::NoFinalRow { session: 7 })
        );
        e.push_session(session(7, r[0], 0, 1, Status::Ok));
        assert_eq!(
            e.push_sample(s(r[1])),
            Err(Refused::NoFinalRow { session: 7 })
        );
        assert_eq!(e.push_sample(s(r[0])), Ok(()));

        let finals = "SELECT count() FROM sessions WHERE status != 'open'";
        for refused in [&["sessions", "samples"][..], &["samples"], &["sessions"]] {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 2).await;
            let hosts = hosts_of(&db, &relays).await;
            let epoch = walk_v03(1, &events, &relays, &hosts, 1_000);
            let mut w = db.writer().await;
            for t in refused {
                db.revoke_insert(t).await;
            }
            assert!(w.commit(&epoch).await.is_err(), "{refused:?}");
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
            let (rows, samples) = (
                ch_count(&db, finals).await,
                ch_count(&db, "SELECT count() FROM samples").await,
            );
            match refused {
                ["sessions", "samples"] => assert_eq!((rows, samples), (0, 0)),
                // #1779, known gap, not the spec: final rows without their samples.
                ["samples"] => assert_eq!((rows, samples), (2, 0)),
                // #1779, known gap, not the spec: samples without their final rows.
                _ => assert_eq!((rows, samples), (0, 4)),
            }
            for t in refused {
                db.grant_insert(t).await;
            }
            w.commit(&epoch).await.unwrap();
            assert_eq!(ch_count(&db, finals).await, 2, "{refused:?}");
            assert_eq!(
                ch_count(&db, "SELECT count() FROM samples").await,
                4,
                "{refused:?}"
            );
        }
    }

    /// The day `d` of the seal times of `locators_cover_every_body`: 2026-12-01 plus `d` days, at noon.
    fn seal_of(d: u8) -> i64 {
        1_796_126_400_000 + i64::from(d) * 86_400_000
    }

    #[derive(Clone, Debug)]
    struct Cover {
        /// Indexes into the pool; an index already stored comes back as a richer row of a stored id.
        events: Vec<usize>,
        day: u8,
        /// The step whose right is revoked for the first commit.
        fault: Option<usize>,
        /// A locator pushed above 300 parts in one partition before the commit.
        parts: Option<usize>,
    }

    fn cover() -> impl Strategy<Value = Cover> {
        (
            prop::collection::vec(0..POOL, 1..12),
            0..6u8,
            prop::option::weighted(0.3, 0..V03_STEPS.len()),
            prop::option::weighted(0.05, 0..4usize),
        )
            .prop_map(|(events, day, fault, parts)| Cover {
                events,
                day,
                fault,
                parts,
            })
    }

    const LOCATORS: [Loc; 4] = [Loc::IdIndex, Loc::Tags, Loc::ByTime, Loc::ByAuthor];

    /// Stops the merges of `table` and gives it 301 parts in one partition, one per insert block.
    async fn above_300_parts(db: &TempDb, table: Loc) {
        let ch = db.clickhouse();
        let table = table.as_str();
        ch.query(&format!("SYSTEM STOP MERGES {table}"))
            .execute()
            .await
            .unwrap();
        let columns = match table {
            "id_index" => "'zzzzzzzz', number, 1, 'zzzz'",
            "tags" => "'z', toString(number), number, 1, 'zzzz', 'zzzz', 1",
            "by_time" => "1, number, 'zzzzzzzz', 'zzzz'",
            _ => "'zzzzzzzz', number, 1, 'zzzzzzzz'",
        };
        ch.query(&format!(
            "INSERT INTO {table} SELECT {columns} FROM numbers(301) SETTINGS max_block_size = 1, \
             max_insert_block_size = 1, min_insert_block_size_rows = 1, min_insert_block_size_bytes = 0"
        ))
        .execute()
        .await
        .unwrap();
    }

    // Property: over 200 random epochs (new bodies and richer rows of stored ids, on 6 insert days, a right revoked at
    // a random step, a locator now and then above 300 parts in a partition), each skipped locator insert has its
    // insert day in `marked_day`, and outside the marked days of a locator every `events` row has its row there:
    // `events LEFT ANTI JOIN by_time` (and `by_author`, `id_index`) is empty. Source of truth: the rows read by SQL and
    // the locator rules of docs/spec/data.md#locators (every body row, a richer one included).
    #[test]
    fn locators_cover_every_body() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // Lean bodies first: the second copy of an id is its full, richer row.
        let pool = synthetic(POOL);
        let db = rt.block_on(TempDb::without_fsync());
        let relays = rt.block_on(relays(&db, 2));
        let mut w = rt.block_on(db.writer());
        let mut stored: HashMap<usize, u16> = HashMap::new();
        let mut runner = TestRunner::deterministic();
        let strategy = cover();
        let (mut skips, mut richer) = (0, 0);
        for number in 1..=200u64 {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("epoch {number}: {c:?}");
            let mut epoch = testkit::epoch(number);
            let sealed = seal_of(c.day);
            for &i in &c.events {
                let e = &pool[i];
                match stored.get(&i) {
                    Some(&ins) => {
                        epoch.push_stored(copy_at(e, relays[0], Level::Full), ins);
                        richer += 1;
                    }
                    None => epoch.push(copy_at(e, relays[1], Level::Lean), Seen::New),
                }
            }
            testkit::seal(&mut epoch, sealed, sealed - 1_000);
            rt.block_on(async {
                if let Some(p) = c.parts {
                    above_300_parts(&db, LOCATORS[p]).await;
                }
                let before = marks::list(db.postgres()).await.unwrap().len();
                // A refused step with no row to send, or a locator skipped above 300 parts, does not fail.
                let mut acked = false;
                if let Some(f) = c.fault {
                    refuse(&db, V03_STEPS[f]).await;
                    acked = w.commit(&epoch).await.is_ok();
                    allow(&db, V03_STEPS[f]).await;
                }
                if !acked {
                    w.commit(&epoch)
                        .await
                        .unwrap_or_else(|e| panic!("{at}: {e}"));
                }
                if let Some(p) = c.parts {
                    let after = marks::list(db.postgres()).await.unwrap().len();
                    skips += after - before;
                    db.clickhouse()
                        .query(&format!("SYSTEM START MERGES {}", LOCATORS[p].as_str()))
                        .execute()
                        .await
                        .unwrap();
                }
            });
            let ins = u16::try_from(sealed.div_euclid(86_400_000)).unwrap();
            for &i in &c.events {
                stored.entry(i).or_insert(ins);
            }
        }
        assert!(
            skips > 0 && richer > 0,
            "no skip or no richer row: {skips} {richer}"
        );
        rt.block_on(async {
            // The prefixes as FixedString, the type of the locator column: a JOIN key of FixedString and String is
            // compared as String, and that cast drops the trailing zero bytes, so an id whose 8th byte is 0 would
            // never match its own row (#1775). The pool holds such ids, so the join is checked on them.
            let zero_end = ch_count(
                &db,
                "SELECT count() FROM events WHERE reinterpretAsUInt8(substring(id, 8, 1)) = 0",
            )
            .await;
            assert!(zero_end > 0, "no id8 that ends in a zero byte");
            let marked = marks::list(db.postgres()).await.unwrap();
            let (id8, pk8) = (
                "toFixedString(substring(e.id, 1, 8), 8)",
                "toFixedString(substring(e.pubkey, 1, 8), 8)",
            );
            for (table, on) in [
                (
                    Loc::IdIndex,
                    format!("l.id8 = {id8} AND l.created_at = e.created_at"),
                ),
                (
                    Loc::ByTime,
                    format!("l.kind = e.kind AND l.created_at = e.created_at AND l.id8 = {id8}"),
                ),
                (
                    Loc::ByAuthor,
                    format!("l.pk8 = {pk8} AND l.created_at = e.created_at AND l.id8 = {id8}"),
                ),
            ] {
                let days: Vec<i32> = marked
                    .iter()
                    .filter(|m| m.tbl == table)
                    .map(|m| m.ins)
                    .collect();
                let missing: Vec<(u16, u64)> = db
                    .clickhouse()
                    .query(&format!(
                        "SELECT e.ins, count() FROM events AS e LEFT ANTI JOIN {} AS l ON {on} \
                         WHERE NOT has(CAST(? AS Array(Int32)), toInt32(e.ins)) GROUP BY e.ins",
                        table.as_str()
                    ))
                    .bind(days)
                    .fetch_all()
                    .await
                    .unwrap();
                assert_eq!(missing, [], "{}", table.as_str());
            }
        });
    }

    // Property: an epoch whose `events` or `sightings` insert failed and was sent again adds every row of that table to
    // `repeats.rows` of its partition, in the transaction of W; a body of a stored id adds 1; a failed transaction adds
    // nothing, and a step that the engine acknowledged adds nothing. Source of truth: docs/spec/data.md#compaction and
    // the partitions of the rows the test sent, computed here from `created_at`.
    #[tokio::test]
    async fn repeats_counted() {
        async fn repeats(db: &TempDb) -> Vec<(String, i32, i64)> {
            db.postgres()
                .query(
                    "SELECT tbl, part, rows FROM repeats ORDER BY tbl, part",
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get(0), r.get(1), r.get(2)))
                .collect()
        }
        // 20 events of 2023-11 and 10 of 2023-12.
        let mut events = synthetic(30);
        for (e, at) in events.iter_mut().skip(20).zip(1_702_000_000..) {
            e.created_at = at;
            e.id = e.computed_id();
        }
        for (table, rows) in [("events", [20, 10]), ("sightings", [40, 20])] {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 2).await;
            let epoch = walk_of(testkit::epoch(1), &events, &relays, 1_000, known_copy);
            let mut w = db.writer().await;
            db.revoke_insert(table).await;
            assert!(w.commit(&epoch).await.is_err());
            db.grant_insert(table).await;
            db.refuse_insert_postgres("batch").await;
            assert!(w.commit(&epoch).await.is_err());
            assert_eq!(
                repeats(&db).await,
                [],
                "{table}: a failed transaction added"
            );
            db.allow_insert_postgres("batch").await;
            w.commit(&epoch).await.unwrap();
            assert_eq!(
                repeats(&db).await,
                [
                    (table.to_owned(), 202_311, rows[0]),
                    (table.to_owned(), 202_312, rows[1])
                ],
                "{table}"
            );
        }
        // No fault: nothing repeats. A richer body of a stored id: 1 in its partition.
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let mut w = db.writer().await;
        let e = &events[0];
        let mut first = testkit::epoch(1);
        first.push(copy_at(e, relays[0], Level::Lean), Seen::New);
        testkit::seal(&mut first, SEAL_MS, W_MS);
        w.commit(&first).await.unwrap();
        assert_eq!(repeats(&db).await, []);
        let mut second = testkit::epoch(2);
        second.push_stored(copy_at(e, relays[0], Level::Full), SEAL_DAY);
        testkit::seal(&mut second, SEAL_MS, W_MS);
        w.commit(&second).await.unwrap();
        assert_eq!(repeats(&db).await, [("events".to_owned(), 202_311, 1)]);
    }

    /// Makes the PostgreSQL table `table` (`n integer`) and holds it locked in a session on a thread of its own, until
    /// the returned sender goes. The thread ends the session then, also when the test panics: the runtime of the test
    /// polls no task while it drops the database, and that drop waits for every insert that waits on the lock.
    async fn hold_locked(db: &TempDb, table: &'static str) -> tokio::sync::oneshot::Sender<()> {
        let url = db.postgres_url();
        let (locked, is_locked) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel::<()>();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let (pg, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                    .await
                    .unwrap();
                let connection = tokio::spawn(connection);
                // Two requests: one with BEGIN would make the CREATE a part of the held transaction.
                pg.batch_execute(&format!("CREATE TABLE {table} (n integer)"))
                    .await
                    .unwrap();
                pg.batch_execute(&format!(
                    "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
                ))
                .await
                .unwrap();
                let _ = locked.send(());
                let _ = released.await;
                drop(pg);
                let _ = connection.await;
            });
        });
        is_locked
            .await
            .unwrap_or_else(|_| panic!("the lock session ended before its lock"));
        release
    }

    /// Waits until `n` `id_index` inserts run (`system.processes`) and `n` sessions of this database wait on a lock
    /// (`pg_stat_activity`): the held inserts of `skipped_locator_runs_beside_next_epoch`. The server lists an insert,
    /// and its view reaches the lock, some time after the client sent it; neither count goes down while the lock is
    /// held, so a count above `n` or a count that never comes fails.
    async fn until_held(db: &TempDb, n: u8) {
        let inserts = "SELECT count() FROM system.processes WHERE current_database = currentDatabase() \
                       AND query_kind = 'Insert' AND startsWith(query, 'INSERT INTO `id_index`')";
        let waiting = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                       AND wait_event_type = 'Lock'";
        let mut held = (0, 0);
        for _ in 0..10_000 {
            held = (ch_count(db, inserts).await, pg_count(db, waiting).await);
            assert!(
                held.0 <= n.into() && held.1 <= n.into(),
                "{held:?} held, not {n}"
            );
            if held == (n.into(), n.into()) {
                return;
            }
        }
        panic!("{held:?} held, not {n}");
    }

    /// A query of `ch` with the id `id` that runs until it is stopped: 10,000 blocks of 100 rows, each block 0.1 s, so
    /// the engine checks a cancel between blocks. Its client is held by the task.
    fn hold(
        ch: clickhouse::Client,
        id: &str,
    ) -> tokio::task::JoinHandle<Result<(), clickhouse::error::Error>> {
        let id = id.to_owned();
        tokio::spawn(async move {
            ch.query(
                "SELECT count() FROM numbers(1000000) WHERE sleepEachRow(0.001) = 0 SETTINGS max_block_size = 100",
            )
            .with_setting("query_id", id)
            .execute()
            .await
        })
    }

    /// Stops the query `id` that this test started, as the admin user, and waits for it to end.
    async fn kill(db: &TempDb, id: &str) {
        db.clickhouse()
            .query("KILL QUERY WHERE query_id = ? SYNC")
            .bind(id)
            .execute()
            .await
            .unwrap();
        assert_eq!(running(db, id).await, 0);
    }

    /// The text and the debug form of `e`: neither may hold the token.
    fn has_token(e: &bigbrotr_store::Error, token: &str) -> bool {
        e.to_string().contains(token) || format!("{e:?}").contains(token)
    }

    // Property: an `events` INSERT with the chain id whose client died still runs on the server, and the start of the
    // next process stops it: `chain_inserts_running` is 1 before `stop_earlier_inserts`; when it returns, the admin
    // user finds that insert in `system.processes` no more, and no row of it is in `events`. Not `chain_inserts_running`
    // after the stop: it also counts the stop's own `SELECT 1`, which the server lists until a moment after its answer
    // (`earlier_running`). Source of truth: the id built here from the token read by SQL, `system.processes` as the
    // admin user, and docs/spec/data.md#writer-stopped (the server goes on with an INSERT after its client dies). The
    // insert of 400,000 rows is held by the engine for a known time (one sleep per block of 1,000 rows), never by its
    // size, so its run is no race.
    #[tokio::test]
    async fn earlier_insert_cancelled_at_start() {
        let db = TempDb::without_fsync().await;
        let id = chain_id(&db, "events", &token(&db).await);
        let ch = db.clickhouse_as("collect");
        let insert = tokio::spawn({
            let id = id.clone();
            async move {
                ch.query(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                     SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                     toFixedString('', 64), [], '', 0, 'meta', 20796 FROM numbers(400000) \
                     WHERE sleepEachRow(0.0001) = 0 SETTINGS max_block_size = 1000",
                )
                .with_setting("query_id", id)
                .execute()
                .await
            }
        });
        until_running(&db, &id, &insert).await;
        // The client dies: its connection closes, and the server goes on with the insert.
        insert.abort();
        assert!(insert.await.unwrap_err().is_cancelled());
        let collect = db.store_as("collect").await;
        assert_eq!(collect.chain_inserts_running().await.unwrap(), 1);
        assert_eq!(earlier_running(&db, &id).await, 1);

        db.writer().await.stop_earlier_inserts().await.unwrap();
        assert_eq!(earlier_running(&db, &id).await, 0);
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
    }

    // Property: two starts that stop the same earlier insert at once leave it running no more, and an error of either
    // holds no token. Source of truth: `system.processes` as the admin user (`earlier_running`), and the token read by
    // SQL.
    #[tokio::test]
    async fn two_starts_stop_one_earlier_insert() {
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let id = chain_id(&db, "events", &token);
        let earlier = hold(db.clickhouse_as("collect"), &id);
        until_running(&db, &id, &earlier).await;
        let (a, b) = (db.writer().await, db.writer().await);
        let (ra, rb) = tokio::join!(a.stop_earlier_inserts(), b.stop_earlier_inserts());
        for r in [ra, rb] {
            if let Err(e) = r {
                assert!(!has_token(&e, &token), "an error holds the token");
            }
        }
        assert_eq!(earlier_running(&db, &id).await, 0);
        assert!(earlier.await.unwrap().is_err());
    }

    // Property: a locator insert has no chain id, so the `id_index` insert of epoch n, skipped at its deadline and
    // still running on the server, does not fail epoch n + 1: its first commit returns `Ok` while both `id_index`
    // inserts run, and `marked_day` holds the day of n. The inserts of relays, events, sightings and sessions carry
    // the chain id of their table; the locator inserts carry none. Source of truth: a materialized view of `id_index`
    // into a PostgreSQL table that a second session of this test holds locked, so each `id_index` insert waits on
    // that lock until the test ends the session, never on a clock (an insert delay of the table runs out under load,
    // and KILL does not end it); `system.processes`, `system.query_log` and `pg_stat_activity` as the admin user, the
    // ids built here, and the marks read by SQL. The hang guard of each commit fails a writer that waits for the held
    // insert of the epoch before.
    #[tokio::test]
    async fn skipped_locator_runs_beside_next_epoch() {
        use bigbrotr_store::pg::rows::marked_day::{self, Locator};
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let release = hold_locked(&db, "id_index_hold").await;
        // The PostgreSQL of the tests as ClickHouse reaches it on the network of compose.yaml, with the user and the
        // password of BB_TEST_POSTGRES.
        let pg: tokio_postgres::Config = db.postgres_url().parse().unwrap();
        let password = String::from_utf8(pg.get_password().unwrap().to_vec()).unwrap();
        let ch = db.clickhouse();
        ch.query(&format!(
            "CREATE TABLE id_index_hold (n Int32) \
             ENGINE = PostgreSQL('postgres:5432', '{}', 'id_index_hold', '{}', '{password}')",
            db.name(),
            pg.get_user().unwrap()
        ))
        .execute()
        .await
        .unwrap();
        ch.query("CREATE MATERIALIZED VIEW id_index_held TO id_index_hold AS SELECT 1 AS n FROM id_index")
            .execute()
            .await
            .unwrap();
        let relays = relays(&db, 2).await;
        let events = synthetic(40);
        let mut w = db.writer().await;
        let guard = Duration::from_secs(120);
        tokio::time::timeout(guard, w.commit(&walk(1, &events[..20], &relays, 1_000)))
            .await
            .expect("epoch 1 waited for its held locator insert")
            .unwrap();
        until_held(&db, 1).await;
        tokio::time::timeout(guard, w.commit(&walk(2, &events[20..], &relays, 2_000)))
            .await
            .expect("epoch 2 waited for the held locator insert of epoch 1")
            .unwrap();
        until_held(&db, 2).await;
        let marks = marked_day::list(db.postgres()).await.unwrap();
        assert_eq!(
            marks.iter().map(|m| (m.tbl, m.ins)).collect::<Vec<_>>(),
            [(Locator::IdIndex, i32::from(SEAL_DAY))]
        );
        drop(release);

        ch.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
        let ids: Vec<(String, String)> = ch
            .query(
                "SELECT DISTINCT splitByChar('.', tables[1])[2], query_id FROM system.query_log \
                 WHERE current_database = currentDatabase() AND user = 'collect' AND query_kind = 'Insert' \
                 AND type = 'QueryStart'",
            )
            .fetch_all()
            .await
            .unwrap();
        for (table, id) in &ids {
            if [
                "hosts",
                "relays",
                "events",
                "sightings",
                "checks",
                "sessions",
                "samples",
            ]
            .contains(&table.as_str())
            {
                assert_eq!(id, &chain_id(&db, table, &token), "{table}");
            } else {
                assert!(!id.starts_with("chain:"), "{table} has a chain id");
            }
        }
        let tables: BTreeSet<&str> = ids.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            tables,
            BTreeSet::from([
                "by_author",
                "by_time",
                "events",
                "hosts",
                "id_index",
                "relays",
                "sessions",
                "sightings",
                "tags"
            ])
        );
    }

    // Property: a query of `reader` that holds the public start of a chain id (`chain:<database>:events`), or the id
    // with a wrong token, holds nothing: `stop_earlier_inserts` and the next `Writer::commit` return `Ok`,
    // `chain_inserts_running` is 0, and neither query of `reader` is stopped. `reader` gets ACCESS_DENIED on
    // `system.processes` and `system.query_log`, so it cannot learn the token. Source of truth:
    // docs/spec/security.md#hostile-reader, `system.processes` as the admin user, and the batch row read by SQL.
    #[tokio::test]
    async fn foreign_query_holds_no_chain_id() {
        let db = TempDb::without_fsync().await;
        let public = format!("chain:{}:events", db.name());
        let wrong: String = db
            .postgres()
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await
            .unwrap()
            .get(0);
        let wrong = chain_id(&db, "events", &wrong);
        let held = [
            hold(db.clickhouse_as("reader"), &public),
            hold(db.clickhouse_as("reader"), &wrong),
        ];
        until_running(&db, &public, &held[0]).await;
        until_running(&db, &wrong, &held[1]).await;

        let relays = relays(&db, 2).await;
        let mut w = db.writer().await;
        w.stop_earlier_inserts().await.unwrap();
        w.commit(&walk(1, &synthetic(20), &relays, 1_000))
            .await
            .unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
        let collect = db.store_as("collect").await;
        assert_eq!(collect.chain_inserts_running().await.unwrap(), 0);
        assert_eq!(running(&db, &public).await, 1);
        assert_eq!(running(&db, &wrong).await, 1);

        let reader = db.clickhouse_as("reader");
        for sql in [
            "SELECT query_id FROM system.processes",
            "SELECT query_id FROM system.query_log",
        ] {
            let e = reader
                .query(sql)
                .fetch_all::<String>()
                .await
                .unwrap_err()
                .to_string();
            assert!(e.contains("(ACCESS_DENIED)"), "{sql}: {e}");
        }
        kill(&db, &public).await;
        kill(&db, &wrong).await;
        for h in held {
            assert!(h.await.unwrap().is_err());
        }
    }

    // Property: when a query of another user holds the true chain id of `events` (a test that read the token), the
    // replace of the start fails, and so does an epoch: each error names `events` and holds no token; once that query
    // ended, the same epoch is acknowledged. `collect` counts that query: it reads the id of another user's query.
    // Source of truth: the token read by SQL, and the batch row read by SQL.
    #[tokio::test]
    async fn replace_refused_names_the_table() {
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let id = chain_id(&db, "events", &token);
        let held = hold(db.clickhouse_as("reader"), &id);
        until_running(&db, &id, &held).await;
        // `collect` reads the id of a query of another user: the whole id counts, whoever runs it.
        let collect = db.store_as("collect").await;
        assert_eq!(collect.chain_inserts_running().await.unwrap(), 1);

        let relays = relays(&db, 2).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        let e = w.stop_earlier_inserts().await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ChainHeld { table: "events" }),
            "{e}"
        );
        assert!(e.to_string().contains("events"), "{e}");
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(e.exit_code(), 1);
        let e = w.commit(&epoch).await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ChainHeld { table: "events" }),
            "{e}"
        );
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);

        kill(&db, &id).await;
        assert!(held.await.unwrap().is_err());
        w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }

    // Property: a retry beside the writer's own earlier insert, which the server still runs after a lost connection,
    // fails with the error of the held id and acknowledges nothing; once that insert ended, the epoch sent again is
    // acknowledged (docs/spec/data.md#writer-stopped, "The inserts with a chain id"). Source of truth: the token read
    // by SQL, and the batch row read by SQL.
    #[tokio::test]
    async fn retry_beside_own_insert_fails_the_epoch() {
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let id = chain_id(&db, "sightings", &token);
        let held = hold(db.clickhouse_as("collect"), &id);
        until_running(&db, &id, &held).await;

        let relays = relays(&db, 2).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        let e = w.commit(&epoch).await.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ChainHeld { table: "sightings" }),
            "{e}"
        );
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);

        kill(&db, &id).await;
        assert!(held.await.unwrap().is_err());
        w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }

    /// `n` events in each of `months` months from 2023-01-01 plus `shift` seconds on, so an epoch of them sends one
    /// `events` insert per month. Each start is 31 days after the one before, so with a shift under a day the drift
    /// stays under 28 days and no month is skipped.
    fn months(months: u64, n: usize, shift: u64) -> Vec<Event> {
        (0..months)
            .flat_map(|m| {
                bigbrotr_replay::fixtures::synthetic_at(n, 1_672_531_200 + shift + m * 31 * 86_400)
            })
            .collect()
    }

    // Property: epochs whose bodies span 40 months, committed one after another by one writer with no retry, are each
    // acknowledged by their first `commit`. The 40 `events` inserts of an epoch carry one chain id and go back to back,
    // and the server lists an answered insert until a moment after its answer (#1518); with no wait at code 216, the
    // next insert failed beside that ended insert, `ChainHeld` (the red hosted runs of #1834). The window is wide only
    // on a loaded server, so on an idle one this test passes without the fix too. Source of truth: the batch rows and
    // the months of `events`, read by SQL.
    #[tokio::test]
    async fn epochs_of_many_months_acknowledged_at_once() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let mut w = db.writer().await;
        for number in 1..=5_u64 {
            let events = months(40, 2, number * 1_000);
            w.commit(&walk(number, &events, &relays, number * 100))
                .await
                .unwrap();
        }
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 5);
        assert_eq!(
            ch_count(
                &db,
                "SELECT uniqExact(toYYYYMM(toDateTime(created_at))) FROM events"
            )
            .await,
            40
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM events FINAL").await, 400);
    }

    /// Whether a writer of `db` waits at code 216 before `task`, which runs it, ends: its read of `system.processes`
    /// by one id runs, as the admin user lists it (`ChainIds::unlisted` reads again every 2 ms until the id goes, up
    /// to 60 s; the admin's own read has another user). Each side is a fact, so the loop has no wall-clock bound.
    async fn waited<T>(db: &TempDb, task: &tokio::task::JoinHandle<T>) -> bool {
        let sql = "SELECT count() FROM system.processes WHERE current_database = ? AND user = 'collect' \
                   AND position(query, 'FROM system.processes WHERE query_id') > 0";
        loop {
            let waits: u64 = db
                .clickhouse()
                .query(sql)
                .bind(db.name())
                .fetch_one()
                .await
                .unwrap();
            if waits > 0 {
                return true;
            }
            if task.is_finished() {
                return false;
            }
        }
    }

    /// `w` commits `epoch` in a task of its own, while a query with the id `id` held by `ch` runs: the writer meets
    /// code 216 and waits; the query is still running (never cancelled) when this kills it, and the task gives back
    /// the writer and its result.
    async fn commit_beside_held(
        db: &TempDb,
        ch: clickhouse::Client,
        id: &str,
        mut w: bigbrotr_store::writer::Writer,
        epoch: Epoch,
    ) -> (
        bigbrotr_store::writer::Writer,
        Result<Ack, bigbrotr_store::Error>,
    ) {
        let held = hold(ch, id);
        until_running(db, id, &held).await;
        let task = tokio::spawn(async move {
            let done = w.commit(&epoch).await;
            (w, done)
        });
        assert!(
            waited(db, &task).await,
            "the writer did not wait at code 216"
        );
        assert_eq!(
            earlier_running(db, id).await,
            1,
            "the held query was cancelled"
        );
        kill_held(db, id).await;
        assert!(held.await.unwrap().is_err());
        task.await.unwrap()
    }

    /// Stops the held query `id` of this test (`hold`), as the admin user, with one cancel. Not `SYNC`: it sends the
    /// cancel by id again until no query matches, and so it would also stop the insert that a waiting writer sends
    /// again with that id once the held query is gone. The caller waits for the end of the held query's task.
    async fn kill_held(db: &TempDb, id: &str) {
        db.clickhouse()
            .query("KILL QUERY WHERE query_id = ? AND position(query, 'sleepEachRow') > 0 ASYNC")
            .bind(id)
            .execute()
            .await
            .unwrap();
    }

    // Property: when every earlier request of the writer with a chain id was answered (its stop, its first try, its
    // second try), code 216 on the next insert with that id waits until the server lists the id no more, then sends
    // the insert again, and the epoch is acknowledged; the server lists the writer's own ended insert so (#1518,
    // #1834), and a held query stands in for it here. The wait cancels nothing: the held query of `collect`, or of
    // `reader` with the true id, runs until this test kills it. A new writer with no stop does not wait: it fails
    // with `ChainHeld` and leaves the query running, as the retry rule needs (docs/spec/data.md#writer-stopped).
    // Source of truth: the token read by SQL, `system.processes` as the admin user, and the batch rows read by SQL.
    #[tokio::test]
    async fn answered_id_waits_for_its_listed_query() {
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let id = chain_id(&db, "sightings", &token);
        let relays = relays(&db, 2).await;
        let epoch = |n: u64| walk(n, &months(2, 10, n * 1_000), &relays, n * 100);
        let mut w = db.writer().await;

        // A new writer: no request with the id was answered.
        let held = hold(db.clickhouse_as("collect"), &id);
        until_running(&db, &id, &held).await;
        // The tries of one epoch send the same `Epoch` (its journal row is compared byte for byte).
        let first = epoch(1);
        let task = tokio::spawn(async move {
            let done = w.commit(&first).await;
            (w, first, done)
        });
        assert!(!waited(&db, &task).await, "the new writer waited");
        let (w, first, done) = task.await.unwrap();
        let e = done.unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::ChainHeld { table: "sightings" }),
            "{e}"
        );
        assert_eq!(
            earlier_running(&db, &id).await,
            1,
            "the new writer cancelled it"
        );
        kill(&db, &id).await;
        assert!(held.await.unwrap().is_err());

        // The stop answered the id (no step before `sightings` sends it).
        w.stop_earlier_inserts().await.unwrap();
        let (w, done) = commit_beside_held(&db, db.clickhouse_as("collect"), &id, w, first).await;
        done.unwrap();
        // The second try answered it.
        let (mut w, done) =
            commit_beside_held(&db, db.clickhouse_as("collect"), &id, w, epoch(2)).await;
        done.unwrap();
        // The first try answered it; hostile: a query of another user with the true id.
        w.commit(&epoch(3)).await.unwrap();
        let (_, done) = commit_beside_held(&db, db.clickhouse_as("reader"), &id, w, epoch(4)).await;
        done.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 4);
    }

    // Property: a writer of collect that lost its lock session while it waited at code 216 sends nothing more: once
    // the held id goes, its request on the lock session fails (or, when it saw the end first, the lock of the other
    // process refuses its new session: `CollectLocked`), and no sighting of that epoch is written. So a live insert of another writer with
    // the id stops this one, and the wait never lets a writer without the lock go on. Source of truth:
    // `pg_terminate_backend`, the lock taken here by a second store, and `sightings` and the batch rows read by SQL.
    #[tokio::test]
    async fn lost_lock_in_the_wait_sends_nothing() {
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let id = chain_id(&db, "sightings", &token);
        let relays = relays(&db, 2).await;
        let collect = db.store_as("collect").await;
        let mut a = collect
            .collect_writer(collect.collect_lock().await.unwrap())
            .await
            .unwrap();
        a.stop_earlier_inserts().await.unwrap();
        a.commit(&walk(1, &synthetic(10), &relays, 100))
            .await
            .unwrap();
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 20);

        let held = hold(db.clickhouse_as("collect"), &id);
        until_running(&db, &id, &held).await;
        let second = walk(2, &months(2, 10, 5_000), &relays, 200);
        let task = tokio::spawn(async move { a.commit(&second).await });
        assert!(
            waited(&db, &task).await,
            "the writer did not wait at code 216"
        );
        db.postgres()
            .query(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE datname = current_database() AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap();
        let other = db.store_as("collect").await;
        let _held = other.collect_lock().await.unwrap();
        kill_held(&db, &id).await;
        assert!(held.await.unwrap().is_err());

        // The request on the ended session fails, or the writer already saw the end and its new session is refused.
        let e = task.await.unwrap().unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::CollectLocked)
                || matches!(&e, bigbrotr_store::Error::Postgres { at, .. } if at == "prove the collect lock"),
            "{e}"
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 20);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }
}
