//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::collections::{HashMap, HashSet};

use bigbrotr_core::session::Status;
use bigbrotr_core::{Access, Event, Level, RelayId, SessionId};
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Change, CursorMove, Epoch, SessionMethod, SessionRow, Stream};

use chain_common::*;

mod chain {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use bigbrotr_store::chain::{COLD_QUOTA_MAX, Item};
    use bigbrotr_store::dedupe::Map;
    use bigbrotr_store::pg::rows::wanted;
    use bigbrotr_store::writer::Hot;
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    use super::*;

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

    /// The months of the random epochs: two hot, five cold.
    const RANDOM_MONTHS: [u32; 7] = [
        202_612, 202_611, 202_301, 202_302, 202_303, 202_304, 202_305,
    ];
    /// The steps that a random epoch can refuse.
    const FAULTS: [&str; 6] = [
        "events",
        "sightings",
        "id_index",
        "tags",
        "sessions",
        "batch",
    ];

    /// A step of a random epoch, in the order the chain receives it.
    #[derive(Clone, Debug)]
    enum Op {
        /// A new event of a month, from a relay.
        Copy(usize, usize),
        /// One of the 4 newest events again, often still in a cold buffer, from the relay this many places after the
        /// one that brought it: a copy, or a `neg` announcement when true.
        Again(prop::sample::Index, usize, bool),
        /// The hot history month becomes this cold month, or none.
        Hot(Option<usize>),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            3 => (0..3usize, 0..RANDOM_MONTHS.len()).prop_map(|(k, m)| Op::Copy(k, m)),
            3 => (any::<prop::sample::Index>(), 1..3usize, any::<bool>())
                .prop_map(|(i, off, neg)| Op::Again(i, off, neg)),
            2 => prop::option::of(2..RANDOM_MONTHS.len()).prop_map(Op::Hot),
        ]
    }

    #[derive(Clone, Debug)]
    struct Random {
        ops: Vec<Op>,
        /// Per relay: 1 opens a session, 2 ends the open one, 0 neither.
        sessions: Vec<u8>,
        advance_ms: i64,
        fault: Option<usize>,
        crash: bool,
    }

    fn random() -> impl Strategy<Value = Random> {
        (
            prop::collection::vec(op(), 0..20),
            prop::collection::vec(0..3u8, 3),
            prop_oneof![Just(2_000i64), 0..400_000i64],
            prop::option::weighted(0.3, 0..FAULTS.len()),
            prop::bool::weighted(0.03),
        )
            .prop_map(|(ops, sessions, advance_ms, fault, crash)| Random {
                ops,
                sessions,
                advance_ms,
                fault,
                crash,
            })
    }

    /// A row that the random epochs sent: its id, relay, receive time, and whether a crash lost it.
    struct Sent {
        id: String,
        relay: usize,
        recv: i64,
        lost: bool,
    }

    async fn refuse_step(db: &TempDb, step: &str, on: bool) {
        match (step, on) {
            ("batch", true) => db.refuse_insert_postgres("batch").await,
            ("batch", false) => db.allow_insert_postgres("batch").await,
            (table, true) => db
                .clickhouse()
                .query(&format!(
                    "ALTER TABLE {table} ADD CONSTRAINT refuse CHECK 0"
                ))
                .execute()
                .await
                .unwrap(),
            (table, false) => db
                .clickhouse()
                .query(&format!("ALTER TABLE {table} DROP CONSTRAINT refuse"))
                .execute()
                .await
                .unwrap(),
        }
    }

    /// The checks of a random epoch, after a refused commit and after an acknowledged one: no final row before a row
    /// of its relay received in its window; each `neg` announcement `(id, relay)` keeps its `wanted` row or has its
    /// sighting; after an acknowledgement, each `pinned` is the oldest row of its relay that is neither in the record
    /// nor lost; `doctor` finds no session beyond data, no cursor beyond acknowledged data, no sighting without its
    /// body.
    async fn random_checks(
        db: &TempDb,
        relays: &[RelayId],
        sent: &[Sent],
        announced: &[(String, usize)],
        acked: bool,
        at: &str,
    ) {
        let present: HashSet<(String, u32)> = db
            .clickhouse()
            .query("SELECT DISTINCT hex(id), relay FROM sightings")
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .collect();
        let finals: Vec<(u32, i64, i64)> = db
            .clickhouse()
            .query(
                "SELECT relay, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(ended) FROM sessions FINAL \
                 WHERE status != 'open'",
            )
            .fetch_all()
            .await
            .unwrap();
        let wanted = wanted_keys(db).await;
        for (id, k) in announced {
            let key = (id.clone(), relays[*k].0);
            assert!(
                wanted.contains(&key) || present.contains(&key),
                "{at}: the announcement {key:?} has neither its wanted row nor its sighting"
            );
        }
        for (relay, started, ended) in finals {
            for s in sent.iter().filter(|s| relays[s.relay].0 == relay) {
                if (started..ended).contains(&s.recv) {
                    assert!(
                        present.contains(&(s.id.clone(), relay)),
                        "{at}: a final row of relay {relay} ending at {ended} before its row at {}",
                        s.recv
                    );
                }
            }
        }
        if acked {
            for (k, &relay) in relays.iter().enumerate() {
                let oldest = sent
                    .iter()
                    .filter(|s| {
                        s.relay == k && !s.lost && !present.contains(&(s.id.clone(), relay.0))
                    })
                    .map(|s| s.recv)
                    .min();
                assert_eq!(pinned_of(db, relay).await, oldest, "{at}: relay {k}");
            }
        }
        // A final row of an epoch whose transaction failed ends after the W committed: doctor counts it until the
        // retry commits, as it counts any session of an open epoch transaction.
        let invariants = invariants(db).await;
        let names: &[&str] = if acked {
            &[
                "sessions_beyond_data",
                "cursors_beyond_acknowledged",
                "sightings_without_event",
            ]
        } else {
            &["cursors_beyond_acknowledged", "sightings_without_event"]
        };
        for &name in names {
            assert!(
                invariants.contains(&(name, 0)),
                "{at}: {name}: {invariants:?}"
            );
        }
    }

    // Property: the order of `cold_flush_and_session_order` over 200 random epochs of hot and cold rows, known copies
    // and `neg` announcements of earlier events, sessions and moves, with a hot month that turns on and off inside an
    // epoch, a refused step or none and some crashes: a final row is never in the record before a row of its relay
    // received in its window, `pinned` is the receive time of the oldest row of its relay not in the record, and
    // `doctor` finds no session beyond data, no cursor beyond acknowledged data and no sighting without its body.
    // Source of truth: the rows the test sent, the rows read by SQL, and the invariants of `bigbrotr doctor` (lane
    // store-ops).
    #[tokio::test]
    async fn random_epochs() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = TestRunner::deterministic();
        let strategy = random();
        let mut sent: Vec<Sent> = Vec::new();
        // Each `neg` announcement `(id, relay)`: its `wanted` row, written first, is deleted by a move after it.
        let mut announced: Vec<(String, usize)> = Vec::new();
        // Each event sent new, and the relay that brought it.
        let mut bodies: Vec<(Event, usize)> = Vec::new();
        let mut map = Map::new();
        let mut open: [Option<(u64, i64)>; 3] = [None; 3];
        let (mut now, mut recv, mut number, mut next_session) = (CLOCK0, RECV0, 0, 300);
        for step in 0..200 {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            number += 1;
            now += c.advance_ms;
            let mut epoch = testkit::epoch(number);
            for op in &c.ops {
                let (e, k, neg) = match op {
                    &Op::Copy(k, m) => {
                        let e = month_event(&base, starts[m], bodies.len(), 40);
                        bodies.push((e.clone(), k));
                        (e, k, false)
                    }
                    Op::Again(i, off, neg) if !bodies.is_empty() => {
                        let (e, first) = &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                        (e.clone(), (first + off) % 3, *neg)
                    }
                    Op::Again(..) => continue,
                    Op::Hot(m) => {
                        let m = m.map(|m| RANDOM_MONTHS[m]);
                        cold.set_hot(Hot::History(m.into_iter().collect()));
                        continue;
                    }
                };
                // A relay that already has a sighting of the id, not lost, adds no row.
                let id = id_hex(&e);
                if sent.iter().any(|s| s.id == id && s.relay == k && !s.lost) {
                    continue;
                }
                recv += 1;
                if neg {
                    let Some(known) = map.known_id(&e.id) else {
                        continue;
                    };
                    let relay = relays[k];
                    wanted::insert(
                        db.postgres(),
                        i32::try_from(relay.0).unwrap(),
                        std::time::SystemTime::UNIX_EPOCH,
                        &[e.id.0],
                    )
                    .await
                    .unwrap();
                    cold.announced(&mut epoch, known, relay, Access::Anon, recv, now);
                    cold.cursor(
                        &mut epoch,
                        CursorMove {
                            relay,
                            stream: Stream::History,
                            pos: Change::Keep,
                            pinned: Change::Keep,
                            wanted: vec![e.id],
                        },
                    );
                    announced.push((id.clone(), k));
                } else {
                    let a = known_copy(&e, relays[k], recv);
                    let seen = map.enter(&a, number);
                    cold.copy(&mut epoch, a, seen, permit(), now);
                }
                sent.push(Sent {
                    id,
                    relay: k,
                    recv,
                    lost: false,
                });
            }
            for (k, &what) in c.sessions.iter().enumerate() {
                match (what, open[k]) {
                    (1, None) => {
                        recv += 1;
                        next_session += 1;
                        open[k] = Some((next_session, recv));
                        cold.session(
                            &mut epoch,
                            SessionRow {
                                started_ms: recv,
                                ..session(next_session, relays[k], 0, 1, Status::Open)
                            },
                            Change::Keep,
                        );
                    }
                    (2, Some((id, started))) => {
                        recv += 1;
                        let t_from = 1_700_000_000 + id;
                        cold.session(
                            &mut epoch,
                            SessionRow {
                                started_ms: started,
                                ended_ms: recv,
                                ..session(id, relays[k], t_from, t_from + 1, Status::Ok)
                            },
                            Change::Keep,
                        );
                        cold.cursor(&mut epoch, history(relays[k], t_from));
                        open[k] = None;
                    }
                    _ => {}
                }
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            if let Some(f) = c.fault {
                refuse_step(&db, FAULTS[f], true).await;
                let _ = w.commit(&epoch).await;
                random_checks(&db, &relays, &sent, &announced, false, &at).await;
                refuse_step(&db, FAULTS[f], false).await;
            }
            if c.crash {
                // The writer dies with the sealed epoch and the cold rows: what the record lacks now is lost.
                let present: HashSet<(String, u32)> = db
                    .clickhouse()
                    .query("SELECT DISTINCT hex(id), relay FROM sightings")
                    .fetch_all()
                    .await
                    .unwrap()
                    .into_iter()
                    .collect();
                for s in &mut sent {
                    s.lost = !present.contains(&(s.id.clone(), relays[s.relay].0));
                }
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                map = Map::new();
                w.close_open_sessions().await.unwrap();
                open = [None; 3];
                random_checks(&db, &relays, &sent, &announced, false, &at).await;
                // As the new writer numbers: after the last `batch` and `epoch_journal` row.
                number = u64::try_from(
                    pg_count(
                        &db,
                        "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
                         (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
                    )
                    .await,
                )
                .unwrap();
                continue;
            }
            w.commit(&epoch).await.unwrap();
            map.confirm(number);
            random_checks(&db, &relays, &sent, &announced, true, &at).await;
        }
        while !cold.is_empty() {
            number += 1;
            let mut epoch = testkit::epoch(number);
            cold.fill(&mut epoch, now, true);
            testkit::seal(&mut epoch, now, recv);
            w.commit(&epoch).await.unwrap();
        }
        random_checks(&db, &relays, &sent, &announced, true, "drained").await;
        assert!(sent.iter().any(|s| s.lost), "no crash lost a row");
        assert!(sent.len() > bodies.len(), "no event came again");
        assert!(!announced.is_empty(), "no neg announcement");
    }

    /// The live `pos` of `relay` by SQL: `None` with no position or no cursor row.
    async fn live_pos(db: &TempDb, relay: RelayId) -> Option<i64> {
        db.postgres()
            .query_opt(
                "SELECT pos FROM cursor WHERE relay = $1 AND stream = 'live'",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .and_then(|r| r.get(0))
    }

    /// The status of session `id` by SQL as the user `reader`; "none" before its first row.
    async fn status_read(db: &TempDb, id: u64) -> String {
        db.clickhouse_as("reader")
            .query("SELECT toString(status) FROM sessions FINAL WHERE id = ?")
            .bind(id)
            .fetch_optional::<String>()
            .await
            .unwrap()
            .unwrap_or_else(|| "none".to_owned())
    }

    /// The open row of live session `id` of `relay`.
    fn live_open(id: u64, relay: RelayId) -> SessionRow {
        SessionRow {
            method: SessionMethod::Live,
            started_ms: RECV0 - 10_000,
            ..session(id, relay, 0, 0, Status::Open)
        }
    }

    /// The final row of live session `id` of `relay`, ended at `ended`.
    fn live_final(id: u64, relay: RelayId, ended: i64) -> SessionRow {
        SessionRow {
            ended_ms: ended,
            status: Status::Ok,
            ..live_open(id, relay)
        }
    }

    // Property: the moves of one live `pos` that wait for the cold rows of their relay are written in the order in
    // which collect sent them, not in the order of their `ended`. A gap start t1, its answer (a clear) and a new gap
    // start t2 with the earliest `ended`, held by one cold row and released in one epoch, leave `pos` = t2; t1 and the
    // clear alone leave NULL. When the cold wait of t2 ends first (`pinned` moves past its `ended` and past the one of
    // t1, not past the clear's), t1 is written and t2 is not; the clean stop then writes the clear and t2, and `pos`
    // is t2. A history row of the relay, held by the same cold row, does not hold its live rows, and its own history
    // move waits for it. Race: the cold wait ends in another order than the reports, and the stop comes while two
    // rows are held. Restricted: the writer is the user `collect`; the sessions are read as the user `reader`.
    // Source of truth: the order of the rows that the test sent (docs/spec/flow.md#move-order), the `cursor` rows
    // read by SQL, and the invariants of `bigbrotr doctor` (lane store-ops).
    #[tokio::test]
    async fn held_moves_keep_order() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let months = vec![202_305, 202_304];
        let mut f = Feed {
            starts: month_starts(&db, &months).await,
            months,
            base: synthetic(1).remove(0),
            n: 0,
            recv: RECV0,
        };
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let t0 = run.clock.now();
        let (t1, t2) = (RECV0 - 2_000, RECV0 - 1_000);

        // One epoch: r[0] sends t1, a clear and t2, whose end is the earliest; r[1] sends t1 and a clear. A cold row
        // of each relay, received before every end, holds them.
        for &relay in &r[..2] {
            run.send(f.copy(relay, 202_305, 10).0).await;
        }
        let ends = [f.recv + 30, f.recv + 20, f.recv + 10];
        let moves = [Change::Set(t1), Change::Clear, Change::Set(t2)];
        let mut ids = Vec::new();
        for (k, &relay) in r[..2].iter().enumerate() {
            for (i, (&ended, &pos)) in ends.iter().zip(&moves).enumerate().take(3 - k) {
                let id = 10 * (u64::try_from(k).unwrap() + 1) + u64::try_from(i).unwrap();
                run.send(Item::Session(live_open(id, relay), Change::Keep))
                    .await;
                run.send(Item::Session(live_final(id, relay, ended), pos))
                    .await;
                ids.push(id);
            }
        }
        run.send(Item::Watermark(f.recv + 1_000)).await;
        run.epoch().await;
        for &relay in &r[..2] {
            assert_eq!(live_pos(&db, relay).await, None);
        }
        for &id in &ids {
            assert_eq!(status_read(&db, id).await, "open");
        }
        run.epoch_at(t0 + 300_000).await;
        assert_eq!(live_pos(&db, r[0]).await, Some(t2));
        assert_eq!(live_pos(&db, r[1]).await, None);
        for &id in &ids {
            assert_eq!(status_read(&db, id).await, "ok");
        }

        // r[2]: x1 in a month that goes out first, x2 in one that goes out 100 s later. The history row ends after
        // x2, then t1 ends between x1 and x2, the clear after x2, t2 between x1 and t1.
        let t = run.clock.now();
        let (first, x1) = f.copy(r[2], 202_305, 10);
        run.send(first).await;
        run.epoch_at(t + 100_000).await;
        f.recv += 100;
        let (second, x2) = f.copy(r[2], 202_304, 10);
        run.send(second).await;
        let t_from = 1_700_000_000;
        let history_row = |status| SessionRow {
            started_ms: x1 - 1,
            ended_ms: if status == Status::Open { 0 } else { x2 + 5 },
            ..session(40, r[2], t_from, t_from + 10, status)
        };
        run.send(Item::Session(history_row(Status::Open), Change::Keep))
            .await;
        run.send(Item::Session(history_row(Status::Ok), Change::Keep))
            .await;
        run.send(Item::Cursor(history(r[2], t_from))).await;
        for (id, ended, pos) in [
            (41, x1 + 20, Change::Set(t1)),
            (42, x2 + 10, Change::Clear),
            (43, x1 + 10, Change::Set(t2)),
        ] {
            run.send(Item::Session(live_open(id, r[2]), Change::Keep))
                .await;
            run.send(Item::Session(live_final(id, r[2], ended), pos))
                .await;
        }
        run.send(Item::Watermark(x2 + 1_000)).await;
        run.epoch_at(t + 300_000).await;
        assert_eq!(pinned_of(&db, r[2]).await, Some(x2));
        assert_eq!(live_pos(&db, r[2]).await, Some(t1));
        let statuses = [
            status_read(&db, 40).await,
            status_read(&db, 41).await,
            status_read(&db, 42).await,
            status_read(&db, 43).await,
        ];
        assert_eq!(statuses, ["open", "ok", "open", "open"]);
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            None
        );

        run.stop().await;
        assert_eq!(live_pos(&db, r[2]).await, Some(t2));
        assert_eq!(pinned_of(&db, r[2]).await, None);
        for id in 40..44 {
            assert_eq!(status_read(&db, id).await, "ok", "{id}");
        }
        assert_eq!(
            db.store().cursor(r[2], Stream::History).await.unwrap(),
            Some(i64::try_from(t_from).unwrap())
        );
        assert_eq!(broken(&db).await, []);
    }

    /// The changes that the test sent for one cursor column, in order, after the value before any change (`None`),
    /// and the place of the committed one.
    struct Column {
        sent: Vec<Option<i64>>,
        at: usize,
    }

    impl Column {
        fn new() -> Column {
            Column {
                sent: vec![None],
                at: 0,
            }
        }

        /// The committed value: a change at or after the one committed before, never an earlier one. A NULL takes the
        /// first clear that fits, so a later set that went back would find no place.
        fn committed(&mut self, value: Option<i64>, what: &str) {
            let at = (self.at..self.sent.len())
                .find(|&i| self.sent[i] == value)
                .unwrap_or_else(|| {
                    panic!(
                        "{what}: {value:?} is not a change at or after {} of {:?}",
                        self.at, self.sent
                    )
                });
            self.at = at;
        }

        /// A crash: the changes after the committed one are lost.
        fn crashed(&mut self) {
            self.sent.truncate(self.at + 1);
        }
    }

    /// The final rows of a random epoch: (relay, what, how far its `ended` lies before the newest receive time). What:
    /// 0 a live gap start, 1 a live clear, 2 a history session and its history move.
    #[derive(Clone, Debug)]
    struct Moves {
        ops: Vec<Op>,
        finals: Vec<(usize, u8, i64)>,
        advance_ms: i64,
        fault: Option<usize>,
        crash: bool,
    }

    fn moves() -> impl Strategy<Value = Moves> {
        (
            prop::collection::vec(op(), 0..12),
            prop::collection::vec((0..3usize, 0..3u8, 0..40i64), 0..6),
            prop_oneof![Just(2_000i64), 0..400_000i64],
            prop::option::weighted(0.3, 0..FAULTS.len()),
            prop::bool::weighted(0.03),
        )
            .prop_map(|(ops, finals, advance_ms, fault, crash)| Moves {
                ops,
                finals,
                advance_ms,
                fault,
                crash,
            })
    }

    // Property: over 200 random epochs of hot and cold rows, with a refused step or none and some crashes, final rows
    // that move the live `pos` (each set with its own value, or a clear) or a history cursor, whose `ended` lies up to
    // 40 ms before the newest row (so a later row often has the earlier `ended`, and rows wait for cold rows), the
    // committed value of each cursor column never goes back to an earlier change; after the last epoch, with no row
    // held, it is the last change sent. A crash loses only the changes after the committed one. After each
    // acknowledgement `doctor` finds no session beyond data and no cursor beyond acknowledged data. Restricted: the
    // writer is the user `collect`. Source of truth: the list of changes that the test sent, in its order
    // (docs/spec/flow.md#move-order), against the `cursor` rows read by SQL; the invariants of `bigbrotr doctor`.
    #[tokio::test]
    async fn moves_never_go_back() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 3).await;
        let starts = month_starts(&db, &RANDOM_MONTHS).await;
        let base = synthetic(1).remove(0);
        let (mut w, mut cold) = random_writer(&db).await;
        let mut runner = TestRunner::deterministic();
        let strategy = moves();
        let mut live: Vec<Column> = (0..3).map(|_| Column::new()).collect();
        let mut hist: Vec<Column> = (0..3).map(|_| Column::new()).collect();
        let mut last_end = [i64::MIN; 3];
        let (mut bodies, mut crashes, mut passed, mut behind) = (Vec::new(), 0, 0, 0);
        let (mut now, mut recv, mut number, mut next_session, mut t_from) =
            (CLOCK0, RECV0, 0, 300, 1_700_000_000);

        // Reads each column by SQL and checks it against the changes sent.
        async fn check(
            db: &TempDb,
            relays: &[RelayId],
            live: &mut [Column],
            hist: &mut [Column],
            at: &str,
        ) {
            for (k, &relay) in relays.iter().enumerate() {
                live[k].committed(live_pos(db, relay).await, &format!("{at}: live {k}"));
                let h = db.store().cursor(relay, Stream::History).await.unwrap();
                hist[k].committed(h, &format!("{at}: history {k}"));
            }
        }

        for step in 0..200 {
            let c = strategy.new_tree(&mut runner).unwrap().current();
            let at = format!("step {step}: {c:?}");
            number += 1;
            now += c.advance_ms;
            let mut epoch = testkit::epoch(number);
            for op in &c.ops {
                let (e, k) = match op {
                    &Op::Copy(k, m) => {
                        let e = month_event(&base, starts[m], bodies.len(), 40);
                        bodies.push((e.clone(), k));
                        (e, k)
                    }
                    Op::Again(i, off, _) if !bodies.is_empty() => {
                        let (e, first) = &bodies[bodies.len() - 1 - i.index(bodies.len().min(4))];
                        (e.clone(), (first + off) % 3)
                    }
                    Op::Again(..) => continue,
                    Op::Hot(m) => {
                        let m = m.map(|m| RANDOM_MONTHS[m]);
                        cold.set_hot(Hot::History(m.into_iter().collect()));
                        continue;
                    }
                };
                recv += 1;
                cold.copy(
                    &mut epoch,
                    known_copy(&e, relays[k], recv),
                    Seen::New,
                    permit(),
                    now,
                );
            }
            for &(k, what, back) in &c.finals {
                recv += 1;
                next_session += 1;
                let ended = recv - back;
                if what == 2 {
                    t_from += 1;
                    let row = SessionRow {
                        started_ms: ended - 1,
                        ended_ms: ended,
                        ..session(next_session, relays[k], t_from, t_from + 1, Status::Ok)
                    };
                    cold.session(&mut epoch, row, Change::Keep);
                    cold.cursor(&mut epoch, history(relays[k], t_from));
                    hist[k].sent.push(Some(i64::try_from(t_from).unwrap()));
                    continue;
                }
                if ended < last_end[k] {
                    passed += 1;
                }
                last_end[k] = last_end[k].max(ended);
                let pos = if what == 0 {
                    Change::Set(recv)
                } else {
                    Change::Clear
                };
                cold.session(
                    &mut epoch,
                    SessionRow {
                        started_ms: ended - 1,
                        ..live_final(next_session, relays[k], ended)
                    },
                    pos,
                );
                live[k].sent.push((what == 0).then_some(recv));
            }
            cold.fill(&mut epoch, now, false);
            testkit::seal(&mut epoch, now, recv);
            if let Some(f) = c.fault {
                refuse_step(&db, FAULTS[f], true).await;
                let _ = w.commit(&epoch).await;
                check(&db, &relays, &mut live, &mut hist, &at).await;
                refuse_step(&db, FAULTS[f], false).await;
            }
            if c.crash {
                // The writer dies with the sealed epoch and its held rows: the changes not committed are lost.
                check(&db, &relays, &mut live, &mut hist, &at).await;
                for col in live.iter_mut().chain(hist.iter_mut()) {
                    col.crashed();
                }
                crashes += 1;
                drop((w, cold));
                (w, cold) = random_writer(&db).await;
                number = u64::try_from(
                    pg_count(
                        &db,
                        "SELECT greatest((SELECT coalesce(max(epoch), 0) FROM batch), \
                         (SELECT coalesce(max(epoch), 0) FROM epoch_journal))",
                    )
                    .await,
                )
                .unwrap();
                continue;
            }
            w.commit(&epoch).await.unwrap();
            check(&db, &relays, &mut live, &mut hist, &at).await;
            behind += live
                .iter()
                .chain(&hist)
                .filter(|col| col.at + 1 < col.sent.len())
                .count();
            let invariants = invariants(&db).await;
            for name in ["sessions_beyond_data", "cursors_beyond_acknowledged"] {
                assert!(
                    invariants.contains(&(name, 0)),
                    "{at}: {name}: {invariants:?}"
                );
            }
        }
        while !cold.is_empty() {
            number += 1;
            let mut epoch = testkit::epoch(number);
            cold.fill(&mut epoch, now, true);
            testkit::seal(&mut epoch, now, recv);
            w.commit(&epoch).await.unwrap();
        }
        check(&db, &relays, &mut live, &mut hist, "drained").await;
        for (k, col) in live.iter().chain(&hist).enumerate() {
            assert_eq!(
                col.sent[col.at],
                *col.sent.last().unwrap(),
                "column {k}: {:?}",
                col.sent
            );
        }
        assert_eq!(broken(&db).await, []);
        assert!(crashes > 0, "no crash");
        assert!(
            passed > 0,
            "no live row with an earlier end than a row sent before it"
        );
        assert!(behind > 0, "no acknowledgement with a change still held");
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
}
