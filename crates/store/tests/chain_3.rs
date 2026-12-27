//! The writer and the chain on the engines of compose.yaml (docs/spec/flow.md#epoch, docs/spec/data.md#write-chain).
//! The checks are SQL written here from the rules of docs/spec/data.md, never read from the writer.
//! One of the binaries `chain_1` to `chain_4` (#1586); their shared helpers are in `chain_common`.
#![allow(clippy::unwrap_used, clippy::panic)]

mod chain_common;

use std::collections::HashMap;

use bigbrotr_core::session::Status;
use bigbrotr_core::{Event, Level, RelayId, SessionId};
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::testkit::{self, INSERT_INTO, TempDb};
use bigbrotr_store::writer::{Ack, Change, CursorMove, Epoch, Stream};

use chain_common::*;

mod chain {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    use super::*;

    // The whole chain: hosts and checks in step 1 and 3, by_arrival beside the bodies, by_time and by_author beside the
    // other locators, samples beside the final rows, and the repeated rows of an epoch in its transaction.

    use bigbrotr_core::doc::CheckStatus;
    use bigbrotr_core::doc::TransitionState::{Back, Gone};
    use bigbrotr_store::chain::{COLD_QUOTA_MAX, Item};
    use bigbrotr_store::ops::{Hooks, repair};
    use bigbrotr_store::pg::rows::marked_day::{self as marks, Locator as Loc};
    use bigbrotr_store::writer::{
        CheckKind, CheckRow, Claim, Hot, Refused, SampleOutcome, SampleRow, SessionRow, Transition,
        UnsureBodies,
    };

    /// The steps of the chain, by the table each one inserts into, in order, without `transitions` and `retention`,
    /// which `retry_is_idempotent` refuses; `batch` is the transaction.
    const CHAIN_STEPS: [&str; 13] = [
        "hosts",
        "relays",
        "by_arrival",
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

    /// The tables of the chain in ClickHouse, without `transitions` and `retention`, as in `CHAIN_STEPS`.
    const CHAIN_TABLES: [&str; 12] = [
        "hosts",
        "relays",
        "by_arrival",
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
                pos: Change::Set(i64::try_from(t_from).unwrap()),
                pinned: Change::Keep,
            });
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        epoch
    }

    /// Every row that the inserts of the chain left, before any merge, and the `batch` and `cursor` rows: the
    /// lines of each table. The discovery time of a relay is the time of `relay_id` and the chain time a measure, so
    /// neither is compared.
    async fn rows_v03(db: &TempDb) -> Vec<(&'static str, Vec<String>)> {
        let mut out = Vec::new();
        for table in CHAIN_TABLES {
            let columns = if table == "relays" {
                "* EXCEPT (discovered_at)"
            } else {
                "*"
            };
            let text = db
                .clickhouse()
                .query(&format!("SELECT {columns} FROM {table} ORDER BY ALL"))
                .fetch_bytes("TSV")
                .unwrap()
                .collect()
                .await
                .unwrap();
            // The bytes of an id as escapes, so that no two of them read the same.
            let lines = text
                .split(|b| *b == b'\n')
                .map(|l| l.escape_ascii().to_string());
            out.push((table, lines.collect()));
        }
        for (table, sql) in [
            (
                "batch",
                "SELECT concat_ws(' ', epoch, writer, w, ins, rows) FROM batch ORDER BY epoch",
            ),
            (
                "cursor",
                "SELECT concat_ws(' ', relay, pos, 'pinned', pinned) FROM cursor ORDER BY relay",
            ),
        ] {
            let rows = db.postgres().query(sql, &[]).await.unwrap();
            out.push((table, rows.iter().map(|r| r.get(0)).collect()));
        }
        out
    }

    /// The lines of `now` that `before` lacks: what one epoch left in a table. A line that is there twice counts twice.
    fn added(before: &[String], now: &[String]) -> Vec<String> {
        let mut old: HashMap<&String, usize> = HashMap::new();
        for line in before {
            *old.entry(line).or_default() += 1;
        }
        now.iter()
            .filter(|line| match old.get_mut(line) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    false
                }
                _ => true,
            })
            .cloned()
            .collect()
    }

    // Property: a commit stopped at any step of the chain (the right to insert into the table of that step revoked for
    // real, or the `batch` insert refused) acknowledges nothing: no `batch` row, so W does not move, no cursor, no
    // sighting without its body. After the grant, the same epoch leaves the record of a run with no fault,
    // row for row in every table before any merge: a step that the engine acknowledged is not sent again; and its `Ack`
    // counts the rows of the epoch once. A step is a case, with an epoch of its own events, hosts and relays on one
    // pair; the rows that its epoch added are compared, so a wrong step does not make the next one wrong. Source of
    // truth: a twin pair that ran the same epochs with no fault, and the invariant queries of
    // docs/spec/data.md#write-chain.
    #[tokio::test]
    async fn failure_at_each_step_acknowledges_nothing() {
        const EVENTS: usize = 40;
        const RELAYS: usize = 3;
        let (db, twin) = tokio::join!(TempDb::without_fsync(), TempDb::without_fsync());
        for pair in [&db, &twin] {
            for table in CHAIN_TABLES {
                let sql = format!("SYSTEM STOP MERGES {table}");
                pair.clickhouse().query(&sql).execute().await.unwrap();
            }
        }
        let (mut w, mut whole) = (db.writer().await, twin.writer().await);
        let (mut before, mut before_twin) = (rows_v03(&db).await, rows_v03(&twin).await);
        let mut t = Cases::default();
        let events = synthetic(EVENTS * CHAIN_STEPS.len());
        for (n, (step, events)) in (1..).zip(CHAIN_STEPS.into_iter().zip(events.chunks(EVENTS))) {
            t.case(step);
            let mut epochs = Vec::new();
            for pair in [&db, &twin] {
                let relays = relays_of(pair, &format!("step{n}.example.com"), RELAYS).await;
                let hosts = hosts_of(pair, &relays).await;
                epochs.push(walk_v03(n, events, &relays, &hosts, n * 1_000));
            }
            let clean = whole.commit(&epochs.remove(1)).await.unwrap();
            let epoch = epochs.remove(0);

            refuse(&db, step).await;
            t.ok(w.commit(&epoch).await.is_err(), "the commit passed");
            let batches = pg_count(&db, "SELECT count(*) FROM batch").await;
            let cursors = pg_count(&db, "SELECT count(*) FROM cursor").await;
            let done = i64::try_from(n - 1).unwrap();
            t.ok(batches == done, "W moved");
            t.ok(
                cursors == done * i64::try_from(RELAYS).unwrap(),
                "a cursor moved",
            );
            t.eq(sightings_without_event(&db).await, 0);
            if ["hosts", "relays", "events"].contains(&step) {
                let bodies = ch_count(&db, "SELECT count() FROM events").await;
                t.eq(bodies, (n - 1) * u64::try_from(EVENTS).unwrap());
            }
            allow(&db, step).await;
            let ack = w.commit(&epoch).await.unwrap();
            let rows = u64::try_from(EVENTS + (EVENTS + 1 + 2 + 2) * RELAYS).unwrap();
            t.eq((ack.epoch, ack.w_ms, ack.rows), (n, W_MS, rows));
            t.eq((clean.epoch, clean.w_ms, clean.rows), (n, W_MS, rows));

            let (now, now_twin) = tokio::join!(rows_v03(&db), rows_v03(&twin));
            for (k, (table, lines)) in now.iter().enumerate() {
                let got = added(&before[k].1, lines);
                let want = added(&before_twin[k].1, &now_twin[k].1);
                let first = |lines: Vec<String>| lines.into_iter().next().unwrap_or_default();
                t.ok(
                    got == want && !want.is_empty(),
                    format!(
                        "{table}: {} rows, {} with no fault\n  one too much: {}\n  one missing: {}",
                        got.len(),
                        want.len(),
                        first(added(&want, &got)),
                        first(added(&got, &want))
                    ),
                );
            }
            (before, before_twin) = (now, now_twin);
        }
    }

    // Property: a sample goes only beside the final row of its session on its relay: none before any row of the
    // session, none beside its open row, none for the session of another relay. Step 4 writes `sessions`, then
    // `samples`: a refused `sessions` leaves neither the final rows nor a sample (also with `samples` refused); a
    // refused `samples` leaves the final rows, and the journal row of the epoch holds the samples, also of an epoch
    // with no body row. The retry writes what is missing, each row once, and the row is gone. Source of truth: docs/spec/flow.md#epoch (step 4), docs/spec/data.md#samples,
    // the rows read by SQL and the journal bytes cut by the layout of docs/spec/data.md#postgresql.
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
            let finals = if refused == ["samples"] { 2 } else { 0 };
            assert_eq!(final_samples(&db).await, (finals, 0), "{refused:?}");
            assert_eq!(
                journal_samples(&db).await,
                [(1, walked_samples(&events, &relays, 1_000))],
                "{refused:?}"
            );
            for t in refused {
                db.grant_insert(t).await;
            }
            w.commit(&epoch).await.unwrap();
            assert_eq!(final_samples(&db).await, (2, 4), "{refused:?}");
            assert_eq!(
                ch_count(&db, "SELECT count() FROM samples").await,
                4,
                "{refused:?}"
            );
            assert_eq!(journal_samples(&db).await, [], "{refused:?}");
        }

        // An epoch with samples and no body row writes its journal row too, with no entry.
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let mut bare = testkit::epoch(1);
        bare.push_session(session(1_000, relays[0], 0, 1, Status::Ok));
        for (e, claim, outcome) in [
            (&events[0], Claim::Known, SampleOutcome::Served),
            (&events[1], Claim::Elsewhere, SampleOutcome::NotCheckable),
        ] {
            bare.push_sample(sample(relays[0], 1_000, e, claim, outcome))
                .unwrap();
        }
        testkit::seal(&mut bare, SEAL_MS, W_MS);
        let mut w = db.writer().await;
        db.revoke_insert("samples").await;
        assert!(w.commit(&bare).await.is_err());
        assert_eq!(final_samples(&db).await, (1, 0));
        assert_eq!(
            journal_samples(&db).await,
            [(1, walked_samples(&events, &relays, 1_000))]
        );
        assert_eq!(
            pg_count(
                &db,
                "SELECT count(*) FROM epoch_journal WHERE n = 0 AND rows = ''"
            )
            .await,
            1
        );
        db.grant_insert("samples").await;
        w.commit(&bare).await.unwrap();
        assert_eq!(final_samples(&db).await, (1, 2));
        assert_eq!(journal_samples(&db).await, []);
    }

    /// `collect_span`, merged: a relay, and its first and last time in Unix milliseconds.
    async fn collect_span(db: &TempDb) -> Vec<(u32, i64, i64)> {
        db.clickhouse()
            .query(
                "SELECT relay, toUnixTimestamp64Milli(min(first_at)), toUnixTimestamp64Milli(max(last_at)) \
                 FROM collect_span GROUP BY relay ORDER BY relay",
            )
            .fetch_all()
            .await
            .unwrap()
    }

    /// A session of `relay` that started at `at_ms`.
    fn started(id: u64, relay: RelayId, at_ms: i64, status: Status) -> SessionRow {
        SessionRow {
            started_ms: at_ms,
            ..session(id, relay, 0, 1, status)
        }
    }

    /// A connection that collect tried.
    fn tried(kind: CheckKind, host: u32, relay: RelayId, at_ms: i64) -> CheckRow {
        let mut c = CheckRow::new(kind, host, relay.0, at_ms, CheckStatus::Fail);
        c.method = 128;
        c
    }

    // Property: `collect_span` has the first and the last time at which collect read each address, from what its own
    // writer sends: a session from its start to its end, and a connection that failed; a `live` row and the checks of the
    // census say nothing. A session that a crash left open has its start alone, and its end from the close of the next
    // start on. A row that comes twice changes nothing, and neither writer can insert here by itself. Source of truth:
    // docs/spec/data.md#collect-span, and the times written here.
    #[tokio::test]
    async fn collect_span_is_the_times_of_the_rows() {
        const T: i64 = 1_796_860_000_000;
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 5).await;
        let h = hosts_of(&db, &r).await;
        let mut e = testkit::epoch(1);
        for s in [
            started(1, r[0], T, Status::Open),
            started(1, r[0], T, Status::Ok),
            started(2, r[0], T - 5_000, Status::Interrupted),
            started(3, r[4], W_MS - 50_000, Status::Open),
        ] {
            e.push_session(s);
        }
        for c in [
            tried(CheckKind::Read, h[0], r[0], T + 7),
            tried(CheckKind::Open, h[1], r[1], T + 70),
            tried(CheckKind::Open, h[1], r[1], T + 90),
            collect_check(h[2], r[2], T),
        ] {
            e.push_check(c).unwrap();
        }
        testkit::seal(&mut e, SEAL_MS, W_MS);
        let mut w = db.writer().await;
        w.commit(&e).await.unwrap();
        let census = db.clickhouse_as("census");
        for relay in [r[0], r[3]] {
            census
                .query("INSERT INTO checks (type, host, relay, at, round, method) VALUES ('open', 1, ?, 1000, 1, 1)")
                .bind(relay.0)
                .execute()
                .await
                .unwrap();
        }
        let mut want = [
            (r[0].0, T - 5_000, ENDED_MS),
            (r[1].0, T + 70, T + 90),
            (r[4].0, W_MS - 50_000, W_MS - 50_000),
        ];
        assert_eq!(collect_span(&db).await, want);
        assert_eq!(w.close_open_sessions().await.unwrap(), 1);
        want[2].2 = W_MS;
        assert_eq!(collect_span(&db).await, want);

        for table in ["sessions", "checks"] {
            let again = format!("INSERT INTO {table} SELECT * FROM {table}");
            db.clickhouse().query(&again).execute().await.unwrap();
        }
        assert_eq!(collect_span(&db).await, want);
        for user in ["collect", "census"] {
            for table in ["collect_span", "session_span", "tried_day", "check_day"] {
                let by_hand = format!("INSERT INTO {table} (relay) VALUES (9)");
                let refused = db.clickhouse_as(user).query(&by_hand).execute().await;
                let refused = refused.expect_err(user).to_string();
                assert!(refused.contains("ACCESS_DENIED"), "{user}: {refused}");
            }
        }
        assert_eq!(collect_span(&db).await, want);
    }

    // Property: `collect_span` names the newest session of an address on each of its two sockets, and says when it has
    // ended: the row of its end counts beside the one of its start, in any order. Source of truth:
    // docs/spec/data.md#collect-span, and the sessions written here.
    #[tokio::test]
    async fn collect_span_has_the_newest_session() {
        const T: i64 = 1_796_860_000_000;
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let live = |id, relay, status| SessionRow {
            method: bigbrotr_store::writer::SessionMethod::Live,
            ..started(id, relay, T, status)
        };
        let mut w = db.writer().await;
        for (number, rows) in [
            (
                1,
                vec![
                    live(1, r[0], Status::Open),
                    started(2, r[0], T, Status::Ok),
                    started(3, r[1], T, Status::Open),
                    live(4, r[2], Status::Ok),
                ],
            ),
            (
                2,
                vec![live(1, r[0], Status::Ok), live(5, r[2], Status::Open)],
            ),
        ] {
            let mut e = testkit::epoch(number);
            for row in rows {
                e.push_session(row);
            }
            testkit::seal(&mut e, SEAL_MS, W_MS);
            w.commit(&e).await.unwrap();
            let newest: Vec<(u32, String, String)> = db
                .clickhouse()
                .query(
                    "SELECT relay, toString(max(live)), toString(max(history)) FROM collect_span \
                     GROUP BY relay ORDER BY relay",
                )
                .fetch_all()
                .await
                .unwrap();
            let (first, last) = if number == 1 {
                ("(1,0)", "(4,1)")
            } else {
                ("(1,1)", "(5,0)")
            };
            let want = [
                (r[0].0, first, "(2,1)"),
                (r[1].0, "(0,0)", "(3,0)"),
                (r[2].0, last, "(0,0)"),
            ];
            let want =
                want.map(|(relay, live, history)| (relay, live.to_owned(), history.to_owned()));
            assert_eq!(newest, want);
        }
    }

    // Property: `session_span` has the window of each closed `req` and `neg` session on the insert day of its row, also of
    // one that ended the day before, with the kinds that it did not ask for, said as such or as the kinds that it kept, and
    // whether it found an event; one that covered nothing and found nothing says nothing, nor does an open or a live one. A
    // row that comes twice changes nothing.
    // Source of truth: docs/spec/data.md#session-span, and the sessions written here.
    #[tokio::test]
    async fn session_span_is_the_windows_of_the_rows() {
        // 2026-12-10 00:00:00 UTC, day 20797
        const DAY: u16 = 20_797;
        const T: i64 = 20_797 * 86_400_000;
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 2).await;
        let of = |id, relay, (t_from, t_to), ended_ms, found, filter: &str| SessionRow {
            started_ms: T - 60_000,
            ended_ms,
            found,
            filter: filter.to_owned(),
            ..session(id, relay, t_from, t_to, Status::Ok)
        };
        let mut before = testkit::epoch(1);
        before.push_session(of(
            1,
            r[0],
            (10, 20),
            T - 2,
            0,
            r#"{"since":10,"until":19}"#,
        ));
        testkit::seal(&mut before, T - 1, W_MS);
        let mut e = testkit::epoch(2);
        for row in [
            of(2, r[0], (10, 20), T - 1, 7, r#"{"skipped":[[1,4],[7,7]]}"#),
            of(
                3,
                r[0],
                (20, 30),
                T + 5,
                0,
                r#"{"kept":[[0,5],[7,7],[9,65535]]}"#,
            ),
            SessionRow {
                method: bigbrotr_store::writer::SessionMethod::Neg,
                ..of(4, r[0], (20, 30), T + 5, 0, "{}")
            },
            of(5, r[1], (30, 30), T + 5, 3, "{}"),
            of(6, r[1], (30, 30), T + 5, 0, "{}"),
            started(7, r[1], T, Status::Open),
            SessionRow {
                method: bigbrotr_store::writer::SessionMethod::Live,
                ..of(8, r[1], (0, 0), T + 5, 9, "")
            },
        ] {
            e.push_session(row);
        }
        testkit::seal(&mut e, T + 10, W_MS);
        let mut writer = db.writer().await;
        writer.commit(&before).await.unwrap();
        writer.commit(&e).await.unwrap();
        let want = [
            (DAY - 1, r[0].0, "req", "[(10,20,[],0)]"),
            (
                DAY,
                r[0].0,
                "req",
                "[(10,20,[(1,4),(7,7)],1),(20,30,[(6,6),(8,8)],0)]",
            ),
            (DAY, r[0].0, "neg", "[(20,30,[],0)]"),
            (DAY, r[1].0, "req", "[(30,30,[],1)]"),
        ];
        let want = want
            .map(|(day, relay, method, spans)| (day, relay, method.to_owned(), spans.to_owned()));
        for _ in 0..2 {
            let found: Vec<(u16, u32, String, String)> = db
                .clickhouse()
                .query(
                    "SELECT day, relay, toString(s.method), toString(arraySort(groupUniqArrayArray(spans))) \
                     FROM session_span AS s GROUP BY day, relay, s.method ORDER BY day, relay, s.method",
                )
                .fetch_all()
                .await
                .unwrap();
            assert_eq!(found, want);
            let again = "INSERT INTO sessions SELECT * FROM sessions";
            db.clickhouse().query(again).execute().await.unwrap();
        }
    }

    // Property: a row that `collect_span` refuses is refused to the chain, for a session and for a check: the epoch is
    // not acknowledged, and sent again it is stored once more under the same key and is in `collect_span` then. Source of
    // truth: docs/spec/data.md#collect-span ("When a view fails"), and the rows read by SQL.
    #[tokio::test]
    async fn a_time_that_collect_span_refuses_comes_again() {
        const T: i64 = 1_796_860_000_000;
        for table in ["sessions", "checks"] {
            let db = TempDb::without_fsync().await;
            let r = relays(&db, 1).await[0];
            let h = hosts_of(&db, &[r]).await[0];
            let mut e = testkit::epoch(1);
            if table == "sessions" {
                e.push_session(started(1, r, T, Status::Ok));
            } else {
                e.push_check(tried(CheckKind::Open, h, r, T)).unwrap();
            }
            testkit::seal(&mut e, SEAL_MS, W_MS);
            let mut w = db.writer().await;
            let rule = async |sql: &str| {
                let sql = format!("ALTER TABLE collect_span {sql}");
                db.clickhouse().query(&sql).execute().await.unwrap();
            };
            rule("ADD CONSTRAINT none CHECK relay = 0").await;
            assert!(w.commit(&e).await.is_err(), "{table}");
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
            assert_eq!(collect_span(&db).await, []);
            rule("DROP CONSTRAINT none").await;
            w.commit(&e).await.unwrap();
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
            let last = if table == "sessions" { ENDED_MS } else { T };
            assert_eq!(collect_span(&db).await, [(r.0, T, last)], "{table}");
            let keys: u64 = db
                .clickhouse()
                .query(&format!("SELECT uniqExact(relay) FROM {table}"))
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(keys, 1, "{table}");
        }
    }

    // Property: an epoch with 3 `gone`, 1 `back` and 1 horizon, committed twice, leaves 4 `transitions` rows after
    // `FINAL` and 1 `retention` row, each with the values sent; so does the epoch sent again after a refused step,
    // whose `transitions` rows count as repeated only when their own step was refused. The horizon of the next epoch is
    // a row of its own. Source of truth: docs/spec/data.md#transitions (a retried epoch adds no second row),
    // #compaction (`repeats`), and the rows read by SQL.
    #[tokio::test]
    async fn retry_is_idempotent() {
        // Two events of 2023-11 and two of 2023-12.
        let mut events = synthetic(4);
        for (e, at) in events.iter_mut().skip(2).zip(1_702_000_000..) {
            e.created_at = at;
            e.id = e.computed_id();
        }
        let audit = |number: u64, relay: RelayId| {
            let mut e = testkit::epoch(number);
            e.push_session(session(number, relay, 0, 1_800_000_000, Status::Ok));
            let states = [Gone, Gone, Gone, Back];
            let rows: Vec<Transition> = events
                .iter()
                .zip(states)
                .map(|(ev, state)| transition(ev, relay, number, ENDED_MS, state))
                .collect();
            for t in &rows {
                e.push_transition(*t);
            }
            e.push_retention(retention(relay, number, (10, 20), 3));
            testkit::seal(&mut e, SEAL_MS, W_MS);
            let mut rows: Vec<TransitionOf> = rows.iter().map(transition_row).collect();
            rows.sort();
            (e, rows)
        };
        for refused in [
            None,
            Some("transitions"),
            Some("retention"),
            Some("sessions"),
        ] {
            let db = TempDb::without_fsync().await;
            let r = relays(&db, 1).await[0];
            let mut w = db.writer().await;
            let (epoch, want) = audit(1, r);
            if let Some(table) = refused {
                db.revoke_insert(table).await;
                assert!(w.commit(&epoch).await.is_err(), "{table}");
                assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);
                db.grant_insert(table).await;
            }
            w.commit(&epoch).await.unwrap();
            w.commit(&epoch).await.unwrap();
            assert_eq!(transitions(&db).await, want, "{refused:?}");
            let row = |session: u64| (r.0, ENDED_MS, session, "anon".to_owned(), 10, 20, 3);
            assert_eq!(retentions(&db).await, [row(1)], "{refused:?}");
            assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
            let repeats: Vec<(i32, i64)> = db
                .postgres()
                .query(
                    "SELECT part, rows FROM repeats WHERE tbl = 'transitions' ORDER BY part",
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();
            let counted: &[(i32, i64)] = match refused {
                Some("transitions") => &[(202_311, 2), (202_312, 2)],
                _ => &[],
            };
            assert_eq!(repeats, counted, "{refused:?}");

            // The engine skips an equal block without a token too, so the rows do not show the token.
            let tokens: Vec<String> = db
                .query_log(
                    "SELECT Settings['insert_deduplication_token'] FROM system.query_log \
                     WHERE current_database = ? AND type = 'QueryFinish' AND query_kind = 'Insert' \
                     AND has(tables, concat(current_database, '.retention'))",
                    2,
                )
                .await;
            assert!(tokens.iter().all(|t| t == "retention:1"), "{tokens:?}");

            w.commit(&audit(2, r).0).await.unwrap();
            assert_eq!(retentions(&db).await, [row(1), row(2)], "{refused:?}");
        }
    }

    // Property: what a session found gone or back, and its horizon, are written in the epoch of its final row and in no
    // epoch before it, also when the session runs over two epochs or its final row waits for the cold rows of its
    // relay; a session that ends with another status than `ok`, or does not end, leaves none of them. An event gone and
    // back keeps both rows, from two sessions of one epoch or of two. Source of truth: docs/spec/data.md#transitions,
    // docs/spec/flow.md#cold-wait, and the rows read by SQL after each acknowledgement.
    #[tokio::test]
    async fn transitions_go_with_the_ok_final_row() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 2).await;
        let events = synthetic(200);
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let mut want: Vec<TransitionOf> = Vec::new();
        let last = |id: u64, relay: RelayId, status: Status| {
            Item::Session(
                session(id, relay, 0, 1_800_000_000, status),
                Stream::History,
                Change::Keep,
            )
        };
        let sorted = |rows: &[TransitionOf]| {
            let mut rows = rows.to_vec();
            rows.sort();
            rows
        };

        // Session 1 finds nothing, 2 much. 3 is cut off after its rows, 4 fails its spot checks.
        run.send(last(1, r[0], Status::Ok)).await;
        for e in &events {
            let t = transition(e, r[1], 2, ENDED_MS, Gone);
            want.push(transition_row(&t));
            run.send(Item::Transition(t)).await;
        }
        run.send(Item::Retention(retention(r[1], 2, (10, 20), 5)))
            .await;
        run.send(last(2, r[1], Status::Ok)).await;
        for (id, status) in [(3, Status::Interrupted), (4, Status::Inconsistent)] {
            for e in &events {
                run.send(Item::Transition(transition(e, r[0], id, ENDED_MS, Gone)))
                    .await;
            }
            run.send(Item::Retention(retention(r[0], id, (10, 20), 5)))
                .await;
            run.send(last(id, r[0], status)).await;
        }
        run.epoch().await;
        assert_eq!(transitions(&db).await, sorted(&want));
        let horizon = || (r[1].0, ENDED_MS, 2, "anon".to_owned(), 10, 20, 5);
        assert_eq!(retentions(&db).await, [horizon()]);
        assert_eq!(statuses(&db).await.len(), 4);

        // Session 5 runs over two epochs.
        let gone = transition(&events[0], r[0], 5, ENDED_MS + 1, Gone);
        run.send(last(5, r[0], Status::Open)).await;
        run.send(Item::Transition(gone)).await;
        run.epoch().await;
        assert_eq!(transitions(&db).await, sorted(&want));
        run.send(last(5, r[0], Status::Ok)).await;
        run.epoch().await;
        want.push(transition_row(&gone));
        assert_eq!(transitions(&db).await, sorted(&want));

        // The event comes back in the next epoch; another goes and comes back in one epoch.
        for (id, e, ms, state) in [
            (6, &events[0], 2, Back),
            (7, &events[1], 3, Gone),
            (8, &events[1], 4, Back),
        ] {
            let t = transition(e, r[0], id, ENDED_MS + ms, state);
            want.push(transition_row(&t));
            run.send(Item::Transition(t)).await;
            run.send(last(id, r[0], Status::Ok)).await;
        }
        run.epoch().await;
        assert_eq!(transitions(&db).await, sorted(&want));

        // The final row of session 9 waits for a cold row of its relay, session 10 never ends.
        run.send(Item::Copy(
            known_copy(&events[0], r[0], RECV0),
            Seen::New,
            permit(),
        ))
        .await;
        let held = transition(&events[2], r[0], 9, ENDED_MS + 5, Gone);
        run.send(Item::Transition(held)).await;
        run.send(last(9, r[0], Status::Ok)).await;
        run.send(Item::Transition(transition(
            &events[3],
            r[0],
            10,
            ENDED_MS + 6,
            Gone,
        )))
        .await;
        run.epoch().await;
        assert_eq!(statuses(&db).await.len(), 8);
        assert_eq!(transitions(&db).await, sorted(&want));
        run.stop().await;
        want.push(transition_row(&held));
        assert_eq!(statuses(&db).await.len(), 9);
        assert_eq!(transitions(&db).await, sorted(&want));
        assert_eq!(retentions(&db).await, [horizon()]);
    }

    /// The final session rows and the `samples` rows, after the merge.
    async fn final_samples(db: &TempDb) -> (u64, u64) {
        (
            ch_count(
                db,
                "SELECT count() FROM sessions FINAL WHERE status != 'open'",
            )
            .await,
            ch_count(db, "SELECT count() FROM samples FINAL").await,
        )
    }

    /// One sample as docs/spec/data.md#postgresql lays out `epoch_journal.samples`: relay, session, id, created_at,
    /// kind, claim, outcome (the stored numbers), asked_at (ms).
    type JournaledSample = (u32, u64, [u8; 32], u64, u16, i8, i8, i64);

    /// The samples of each `epoch_journal` row, by epoch, read with SQL and cut from the bytes here; `m` is checked.
    async fn journal_samples(db: &TempDb) -> Vec<(i64, BTreeSet<JournaledSample>)> {
        let rows = db
            .postgres()
            .query(
                "SELECT epoch, m, samples FROM epoch_journal ORDER BY epoch",
                &[],
            )
            .await
            .unwrap();
        rows.iter()
            .map(|r| {
                let m: i32 = r.get(1);
                let bytes: Vec<u8> = r.get(2);
                assert_eq!(bytes.len(), usize::try_from(m).unwrap() * 64);
                let samples = bytes
                    .chunks(64)
                    .map(|b| {
                        (
                            u32::from_le_bytes(b[0..4].try_into().unwrap()),
                            u64::from_le_bytes(b[4..12].try_into().unwrap()),
                            b[12..44].try_into().unwrap(),
                            u64::from_le_bytes(b[44..52].try_into().unwrap()),
                            u16::from_le_bytes(b[52..54].try_into().unwrap()),
                            i8::from_le_bytes([b[54]]),
                            i8::from_le_bytes([b[55]]),
                            i64::from_le_bytes(b[56..64].try_into().unwrap()),
                        )
                    })
                    .collect();
                (r.get(0), samples)
            })
            .collect()
    }

    /// The bytes of `samples` in that layout, written here.
    fn samples_bytes(samples: &[JournaledSample]) -> Vec<u8> {
        let mut out = Vec::new();
        for (relay, session, id, created_at, kind, claim, outcome, asked_at) in samples {
            out.extend_from_slice(&relay.to_le_bytes());
            out.extend_from_slice(&session.to_le_bytes());
            out.extend_from_slice(id);
            out.extend_from_slice(&created_at.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&claim.to_le_bytes());
            out.extend_from_slice(&outcome.to_le_bytes());
            out.extend_from_slice(&asked_at.to_le_bytes());
        }
        out
    }

    /// The samples that `walk_v03` gives the session of each relay: `events[0]` known and served (1, 1), `events[1]`
    /// held elsewhere and not checkable (3, 3), asked at the time of `sample`.
    fn walked_samples(
        events: &[Event],
        relays: &[RelayId],
        first_session: u64,
    ) -> BTreeSet<JournaledSample> {
        let mut out = BTreeSet::new();
        for (k, r) in relays.iter().enumerate() {
            let session = first_session + u64::try_from(k).unwrap();
            for (e, number) in [(&events[0], 1), (&events[1], 3)] {
                out.insert((
                    r.0,
                    session,
                    e.id.0,
                    e.created_at,
                    e.kind.0,
                    number,
                    number,
                    1_796_860_600_000,
                ));
            }
        }
        out
    }

    /// The `samples` rows after the merge, as `walked_samples` lays them out, and the `ins` of each.
    async fn samples_rows(db: &TempDb) -> (BTreeSet<JournaledSample>, BTreeSet<u16>) {
        type Row = (u32, u64, String, u64, u16, i8, i8, i64, u16);
        let rows: Vec<Row> = db
            .clickhouse()
            .query(
                "SELECT relay, session, hex(id), created_at, kind, toInt8(claim), toInt8(outcome), \
                 toUnixTimestamp64Milli(asked_at), ins FROM samples FINAL",
            )
            .fetch_all()
            .await
            .unwrap();
        let ins = rows.iter().map(|r| r.8).collect();
        let samples = rows
            .into_iter()
            .map(|r| {
                let id: [u8; 32] = hex::decode(r.2).unwrap().try_into().unwrap();
                (r.0, r.1, id, r.3, r.4, r.5, r.6, r.7)
            })
            .collect();
        (samples, ins)
    }

    /// The status of each session after the merge, by id.
    async fn statuses(db: &TempDb) -> Vec<(u64, String)> {
        db.clickhouse()
            .query("SELECT id, toString(status) FROM sessions FINAL ORDER BY id")
            .fetch_all()
            .await
            .unwrap()
    }

    /// An epoch that writes the open row of the session of each relay, numbered from `first_session` as `walk_v03`.
    fn opened(number: u64, relays: &[RelayId], first_session: u64) -> Epoch {
        let mut epoch = testkit::epoch(number);
        for (k, &r) in relays.iter().enumerate() {
            epoch.push_session(session(
                first_session + u64::try_from(k).unwrap(),
                r,
                0,
                0,
                Status::Open,
            ));
        }
        testkit::seal(&mut epoch, SEAL_MS, W_MS);
        epoch
    }

    /// The start repair of collect in the order of docs/spec/collect.md#start-stop-crash (step 3.0, then the close of
    /// step 3.3), by a new writer: the process that wrote the epoch is gone. Returns the sessions it closed.
    async fn start_repair(db: &TempDb) -> u64 {
        let mut w = db.writer().await;
        w.complete_journal().await.unwrap();
        w.close_open_sessions().await.unwrap()
    }

    // Property: a kill at each point of step 4 leaves a state that the start repair makes whole, as
    // docs/spec/data.md#samples names it. Killed before `sessions` is acknowledged: the start closes each session
    // `interrupted` and writes none of its samples. Killed between `sessions` and `samples`: the final rows stay
    // `ok`, and the start writes their samples from the journal row, with the epoch's `ins`. Killed after both, before
    // the transaction: the start writes the same samples again, which merge. In each case the journal is empty after
    // the start, and a second start changes nothing. Everything runs as the user `collect`. Source of truth: the rows
    // of `sessions` and `samples` read by SQL, the samples the test pushed (`walked_samples`), and the statuses of
    // docs/spec/collect.md#start-stop-crash.
    #[tokio::test]
    async fn step_4_crash_repaired_at_start() {
        let events = synthetic(4);
        for (killed_at, closed, status) in [
            ("sessions", 2, "interrupted"),
            ("samples", 0, "ok"),
            ("batch", 0, "ok"),
        ] {
            let db = TempDb::without_fsync().await;
            let relays = relays(&db, 2).await;
            let hosts = hosts_of(&db, &relays).await;
            let mut w = db.writer().await;
            w.commit(&opened(1, &relays, 1_000)).await.unwrap();
            refuse(&db, killed_at).await;
            assert!(
                w.commit(&walk_v03(2, &events, &relays, &hosts, 1_000))
                    .await
                    .is_err()
            );
            drop(w);
            allow(&db, killed_at).await;
            let want = walked_samples(&events, &relays, 1_000);
            assert_eq!(
                journal_samples(&db).await,
                [(2, want.clone())],
                "{killed_at}"
            );

            for start in 0..2 {
                let at = format!("{killed_at}, start {start}");
                assert_eq!(
                    start_repair(&db).await,
                    if start == 0 { closed } else { 0 },
                    "{at}"
                );
                assert_eq!(
                    statuses(&db).await,
                    [(1_000, status.to_owned()), (1_001, status.to_owned())],
                    "{at}"
                );
                let (samples, ins) = samples_rows(&db).await;
                if status == "ok" {
                    assert_eq!(
                        (samples, ins),
                        (want.clone(), BTreeSet::from([SEAL_DAY])),
                        "{at}"
                    );
                } else {
                    assert_eq!(samples, BTreeSet::new(), "{at}");
                }
                assert_eq!(journal_samples(&db).await, [], "{at}");
                assert_eq!(sightings_without_event(&db).await, 0, "{at}");
            }
            db.known_by_the_rule().await;
        }
    }

    // Property: a start repair stopped inside its completion runs again whole. Killed between `sessions` and
    // `samples`: a start whose `samples` insert is refused, and a start whose delete of the journal row fails after
    // the samples are written, both end with an error and leave the journal row; the next start writes the samples,
    // the rows written twice merge, and the row is gone. No start closes a session: the final rows are `ok`. Source of
    // truth: the rows read by SQL, a PostgreSQL trigger that refuses the delete, and `walked_samples`.
    #[tokio::test]
    async fn start_repair_stopped_in_its_completion() {
        let events = synthetic(4);
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let hosts = hosts_of(&db, &relays).await;
        let mut w = db.writer().await;
        w.commit(&opened(1, &relays, 1_000)).await.unwrap();
        refuse(&db, "samples").await;
        assert!(
            w.commit(&walk_v03(2, &events, &relays, &hosts, 1_000))
                .await
                .is_err()
        );
        drop(w);
        // As a chain leaves it: its number is open, so the completion keeps it.
        db.postgres()
            .batch_execute("INSERT INTO open_epoch (epoch, writer) VALUES (2, 'live')")
            .await
            .unwrap();
        let want = walked_samples(&events, &relays, 1_000);

        // Its `samples` insert refused: no sample, the row stays.
        assert!(db.writer().await.complete_journal().await.is_err());
        assert_eq!(samples_rows(&db).await.0, BTreeSet::new());
        assert_eq!(journal_samples(&db).await, [(2, want.clone())]);
        allow(&db, "samples").await;

        // The delete of the row fails: the samples are written, the row stays.
        db.postgres()
            .batch_execute(
                "CREATE FUNCTION refuse_delete() RETURNS trigger LANGUAGE plpgsql AS \
                 $$BEGIN RAISE EXCEPTION 'delete refused by the test'; END$$; \
                 CREATE TRIGGER refuse_delete BEFORE DELETE ON epoch_journal FOR EACH ROW EXECUTE FUNCTION refuse_delete()",
            )
            .await
            .unwrap();
        assert!(db.writer().await.complete_journal().await.is_err());
        assert_eq!(samples_rows(&db).await.0, want);
        assert_eq!(journal_samples(&db).await, [(2, want.clone())]);
        db.postgres()
            .batch_execute(
                "DROP TRIGGER refuse_delete ON epoch_journal; DROP FUNCTION refuse_delete()",
            )
            .await
            .unwrap();

        assert_eq!(start_repair(&db).await, 0);
        assert_eq!(
            statuses(&db).await,
            [(1_000, "ok".to_owned()), (1_001, "ok".to_owned())]
        );
        assert_eq!(samples_rows(&db).await, (want, BTreeSet::from([SEAL_DAY])));
        assert_eq!(journal_samples(&db).await, []);
    }

    // Property: the `sessions` insert of a killed process that still runs on the server when the next start begins is
    // stopped before the completion reads the final rows: every session whose final row landed is `ok` with its one
    // sample, every other one is closed `interrupted` with none, and some of each are there. 12,000 sessions with ids
    // of 20 digits, in an order spread over the reads: their pairs in one query would pass the 262,144 bytes that the
    // engine takes, so the completion reads them in parts, and a landed row is in each part. Source of truth:
    // `system.processes` as the admin user (the insert by its text), the token read by SQL, the journal row and the open
    // rows written here, and `sessions` and `samples` read by SQL.
    #[tokio::test]
    async fn completion_stops_a_running_final_rows_insert() {
        const N: u64 = 12_000;
        const BASE: u64 = 18_000_000_000_000_000_000;
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let event = &synthetic(1)[0];
        let mut open = testkit::epoch(1);
        for id in BASE..BASE + N {
            open.push_session(session(id, relay, 0, 0, Status::Open));
        }
        testkit::seal(&mut open, SEAL_MS, W_MS);
        db.writer().await.commit(&open).await.unwrap();
        // The journal row of the cut epoch 2: one sample of each session, `events[0]` announced and not served.
        let journaled: Vec<JournaledSample> = (BASE..BASE + N)
            .map(|session| {
                (
                    relay.0,
                    session,
                    event.id.0,
                    event.created_at,
                    event.kind.0,
                    2,
                    2,
                    1_796_860_600_000,
                )
            })
            .collect();
        let m = i32::try_from(journaled.len()).unwrap();
        db.postgres()
            .execute(
                "INSERT INTO epoch_journal (epoch, ins, n, rows, m, samples) VALUES (2, $1, 0, '', $2, $3)",
                &[&i32::from(SEAL_DAY), &m, &samples_bytes(&journaled)],
            )
            .await
            .unwrap();

        let id = chain_id(&db, "sessions", &token(&db).await);
        let ch = db.clickhouse_as("collect");
        let insert = tokio::spawn({
            let id = id.clone();
            async move {
                // One part per block of 50 final rows, one block each 0.1 s: rows land while it runs. 7,919 is a
                // prime that does not divide N, so the ids are each session once, the first blocks spread over all.
                ch.query(&format!(
                    "INSERT INTO sessions (id, relay, access, method, filter, started, ended, status) \
                     SELECT {BASE} + number * 7919 % {N}, {}, 'anon', 'req', '{{}}', fromUnixTimestamp64Milli(1796860000000), \
                     fromUnixTimestamp64Milli(1796860700000), 'ok' FROM numbers({N}) \
                     WHERE sleepEachRow(0.002) = 0 \
                     SETTINGS max_block_size = 50, min_insert_block_size_rows = 50, min_insert_block_size_bytes = 0",
                    relay.0
                ))
                .with_setting("query_id", id)
                .execute()
                .await
            }
        });
        until_running(&db, &id, &insert).await;
        let finals = "SELECT count() FROM sessions WHERE status = 'ok'";
        // A wait for a fact on either side: an insert that ended before its first row landed fails the test.
        loop {
            let ended = insert.is_finished();
            if ch_count(&db, finals).await > 0 {
                break;
            }
            assert!(!ended, "the insert ended before a final row landed");
        }
        insert.abort();
        assert!(insert.await.unwrap_err().is_cancelled());
        assert_eq!(earlier_running(&db, &id).await, 1);

        let closed = start_repair(&db).await;
        let landed = ch_count(&db, finals).await;
        assert!(landed > 0 && landed < N, "{landed} final rows landed");
        // The first read takes the 4,096 lowest ids: a landed row in it, and one after it.
        let low = format!(
            "SELECT countIf(id < {BASE} + 4096), countIf(id >= {BASE} + 4096) FROM sessions WHERE status = 'ok'"
        );
        let (first, after): (u64, u64) = db.clickhouse().query(&low).fetch_one().await.unwrap();
        assert!(first > 0 && after > 0, "{first} and {after}");
        assert_eq!(closed, N - landed);
        let by_status = |status: &'static str| {
            format!(
                "SELECT count() FROM sessions FINAL WHERE status = '{status}' AND \
                 id IN (SELECT session FROM samples FINAL)"
            )
        };
        assert_eq!(ch_count(&db, &by_status("ok")).await, landed);
        assert_eq!(ch_count(&db, &by_status("interrupted")).await, 0);
        assert_eq!(
            ch_count(&db, "SELECT count() FROM samples FINAL").await,
            landed
        );
        assert_eq!(
            ch_count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE status = 'interrupted'"
            )
            .await,
            N - landed
        );
        assert_eq!(journal_samples(&db).await, []);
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
            prop::option::weighted(0.3, 0..CHAIN_STEPS.len()),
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

    // Property: `by_arrival` has one row for every body row of every acknowledged epoch, under the number of that epoch,
    // and no other row, while each other locator skips its insert (above 300 parts in a partition) and `by_arrival` has
    // as many parts itself; `marked_day` has the days of the four and nothing of `by_arrival`. The epochs: new bodies of
    // two months; no body; richer rows of stored ids beside new ones, one that failed at `events` first and was sent
    // again. Source of truth: the `batch` rows and the `events` rows read by SQL: each epoch seals on a day of its own,
    // a new body here is lean with that day as `ins`, and a full row is a richer one of the third epoch.
    #[tokio::test]
    async fn by_arrival_never_skipped() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 1).await;
        let mut events = synthetic(9);
        for (e, at) in events.iter_mut().step_by(3).zip(1_702_000_000..) {
            e.created_at = at;
            e.id = e.computed_id();
        }
        let ch = db.clickhouse();
        ch.query("SYSTEM STOP MERGES by_arrival")
            .execute()
            .await
            .unwrap();
        for epoch in 1..=301u32 {
            ch.query(
                "INSERT INTO by_arrival VALUES (0, toFixedString(toString(?), 8), 1, 1, 'zzzz')",
            )
            .bind(epoch)
            .execute()
            .await
            .unwrap();
        }
        for table in LOCATORS {
            above_300_parts(&db, table).await;
        }
        let mut w = db.writer().await;
        for (number, new, richer) in [
            (1, &events[..5], &events[..0]),
            (2, &[], &[]),
            (3, &events[5..], &events[..3]),
        ] {
            let mut epoch = testkit::epoch(number);
            let sealed = seal_of(u8::try_from(number).unwrap());
            for e in new {
                epoch.push(known_copy_at(e, relays[0], 1, Level::Lean), Seen::New);
            }
            for e in richer {
                let ins = u16::try_from(seal_of(1) / 86_400_000).unwrap();
                epoch.push_stored(known_copy_at(e, relays[0], 1, Level::Full), ins);
            }
            testkit::seal(&mut epoch, sealed, sealed - 1_000);
            if number == 3 {
                refuse(&db, "events").await;
                assert!(w.commit(&epoch).await.is_err());
                allow(&db, "events").await;
            }
            w.commit(&epoch).await.unwrap();
        }
        let batch: Vec<(i64, i32)> = db
            .postgres()
            .query("SELECT epoch, ins FROM batch ORDER BY epoch", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        assert_eq!(batch.len(), 3);
        let columns = "hex(substring(id, 1, 8)), kind, created_at, hex(substring(pubkey, 1, 4))";
        let mut want: Vec<(u64, String, u16, u64, String)> = Vec::new();
        for (epoch, ins) in batch {
            let rows: Vec<(String, u16, u64, String)> = ch
                .query(&format!(
                    "SELECT {columns} FROM events WHERE level = 'lean' AND ins = ? OR level = 'full' AND ? = 3"
                ))
                .bind(ins)
                .bind(epoch)
                .fetch_all()
                .await
                .unwrap();
            let epoch = u64::try_from(epoch).unwrap();
            want.extend(rows.into_iter().map(|(i, k, c, p)| (epoch, i, k, c, p)));
        }
        want.sort();
        assert_eq!(want.len(), 9 + 3);
        let mut found: Vec<(u64, String, u16, u64, String)> = ch
            .query("SELECT epoch, hex(id8), kind, created_at, hex(pk4) FROM by_arrival WHERE epoch > 0")
            .fetch_all()
            .await
            .unwrap();
        found.sort();
        assert_eq!(found, want);
        let marked: BTreeSet<(String, i32)> = db
            .postgres()
            .query("SELECT tbl::text, ins FROM marked_day", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        let days = [1, 3].map(|d| i32::try_from(seal_of(d) / 86_400_000).unwrap());
        let skipped = LOCATORS
            .iter()
            .flat_map(|t| days.map(|d| (t.as_str().to_owned(), d)))
            .collect();
        assert_eq!(marked, skipped);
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
                    refuse(&db, CHAIN_STEPS[f]).await;
                    acked = w.commit(&epoch).await.is_ok();
                    allow(&db, CHAIN_STEPS[f]).await;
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

    // Property: a skipped `tags` insert marks the day of the epoch and the first insert days of its richer rows, an
    // `Unsure` one and one of a refetch, and not that of a copy at the stored level; a skipped `by_time` insert marks the
    // day of the epoch alone. So the rebuild of the marked days brings the tags that the stored `meta` rows did not have.
    // Source of truth: docs/spec/data.md#locators, "Written in the chain", and the tags that the test sent.
    #[tokio::test]
    async fn skipped_tags_mark_richer_days() {
        let db = TempDb::without_fsync().await;
        let relay = relays(&db, 1).await[0];
        let mut w = db.writer().await;
        let mut ev = synthetic(3);
        for e in &mut ev {
            e.tags = vec![vec!["t".to_owned(), "raised".to_owned()]];
            e.id = e.computed_id();
        }
        let day = |n: u8| u16::try_from(seal_of(n) / 86_400_000).unwrap();
        for (n, level) in [(1, Level::Meta), (2, Level::Meta), (3, Level::Full)] {
            let mut epoch = testkit::epoch(u64::from(n));
            let e = &ev[usize::from(n) - 1];
            epoch.push(known_copy_at(e, relay, 1, level), Seen::New);
            testkit::seal(&mut epoch, seal_of(n), seal_of(n) - 1_000);
            w.commit(&epoch).await.unwrap();
        }
        for table in [Loc::Tags, Loc::ByTime] {
            above_300_parts(&db, table).await;
        }
        let mut epoch = testkit::epoch(4);
        epoch.push(known_copy_at(&ev[0], relay, 1, Level::Full), Seen::Unsure);
        epoch.push_stored(known_copy_at(&ev[1], relay, 1, Level::Full), day(2));
        epoch.push(known_copy_at(&ev[2], relay, 1, Level::Full), Seen::Unsure);
        testkit::seal(&mut epoch, seal_of(4), seal_of(4) - 1_000);
        w.commit(&epoch).await.unwrap();

        let marked = marks::list(db.postgres()).await.unwrap();
        let marked: BTreeSet<(&str, i32)> =
            marked.iter().map(|m| (m.tbl.as_str(), m.ins)).collect();
        let want = [("by_time", 4), ("tags", 1), ("tags", 2), ("tags", 4)];
        assert_eq!(marked, want.map(|(t, n)| (t, i32::from(day(n)))).into());
        let tagged = "SELECT uniqExact(id4) FROM tags WHERE value = 'raised'";
        assert_eq!(ch_count(&db, tagged).await, 1);
        repair::rebuild_marked_with(db.store(), None, Hooks::default())
            .await
            .unwrap();
        assert_eq!(ch_count(&db, tagged).await, 3);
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

    // Property: a richer body of a stored id adds 1 to `late` of each mark of its kind whose rebuild is done, in the
    // transaction of W: a commit that failed in ClickHouse or in the transaction adds nothing, and the epoch counts once
    // when it is sent again, also after its ack. A new id, a second copy of the id in one epoch, a mark that waits and a
    // kind with no mark add nothing. Source of truth: docs/spec/statistics.md#level-raise, rule 4, and the bodies that
    // the test sent.
    #[tokio::test]
    async fn late_richer_row_counted() {
        let db = TempDb::without_fsync().await;
        let relays = relays(&db, 2).await;
        let mut w = db.writer().await;
        let mut events = synthetic(6);
        for (e, kind) in events.iter_mut().zip([5, 5, 5, 7, 62, 5]) {
            e.kind = bigbrotr_core::Kind(kind);
            e.id = e.computed_id();
        }
        let mut poorer = testkit::epoch(1);
        for e in &events[..5] {
            poorer.push(known_copy_at(e, relays[0], 1, Level::Meta), Seen::New);
        }
        testkit::seal(&mut poorer, SEAL_MS, W_MS);
        w.commit(&poorer).await.unwrap();
        // `deletion` was rebuilt for the raised kind 5, and still waits for the raised kind 62
        db.postgres()
            .batch_execute(
                "INSERT INTO level_raise (tbl, kind, raised, state, rebuilt_at) VALUES \
                 ('deletion', 5, now(), 'done', now()), ('facet_month', 5, now(), 'done', now()), \
                 ('deletion', 62, now(), 'waiting', NULL)",
            )
            .await
            .unwrap();
        let late = async || -> Vec<(String, i64)> {
            let sql = "SELECT tbl || ' ' || kind, late FROM level_raise ORDER BY tbl, kind";
            let rows = db.postgres().query(sql, &[]).await.unwrap();
            rows.iter().map(|r| (r.get(0), r.get(1))).collect()
        };
        let want = |n: i64| {
            [("deletion 5", n), ("deletion 62", 0), ("facet_month 5", n)]
                .map(|(mark, late)| (mark.to_owned(), late))
        };

        let mut richer = testkit::epoch(2);
        richer.push_stored(
            known_copy_at(&events[0], relays[0], 1, Level::Full),
            SEAL_DAY,
        );
        richer.push_stored(
            known_copy_at(&events[0], relays[1], 1, Level::Full),
            SEAL_DAY,
        );
        richer.push_stored(
            known_copy_at(&events[3], relays[0], 1, Level::Full),
            SEAL_DAY,
        );
        richer.push_stored(
            known_copy_at(&events[4], relays[0], 1, Level::Full),
            SEAL_DAY,
        );
        richer.push(
            known_copy_at(&events[5], relays[0], 1, Level::Full),
            Seen::New,
        );
        testkit::seal(&mut richer, SEAL_MS + 86_400_000, W_MS);
        for step in ["events", "id_index", "batch"] {
            refuse(&db, step).await;
            assert!(w.commit(&richer).await.is_err(), "{step}");
            assert_eq!(late().await, want(0), "{step}");
            allow(&db, step).await;
        }
        w.commit(&richer).await.unwrap();
        assert_eq!(late().await, want(1));
        w.commit(&richer).await.unwrap();
        assert_eq!(late().await, want(1));
        let row = "SELECT concat(toString(level), ' ', toString(ins)) FROM events FINAL WHERE id = unhex(?)";
        let row: String = db
            .clickhouse()
            .query(row)
            .bind(id_hex(&events[0]))
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(row, format!("full {SEAL_DAY}"));

        let mut next = testkit::epoch(3);
        for e in &events[1..3] {
            next.push_stored(known_copy_at(e, relays[0], 1, Level::Full), SEAL_DAY);
        }
        testkit::seal(&mut next, SEAL_MS + 86_400_000, W_MS);
        w.commit(&next).await.unwrap();
        assert_eq!(late().await, want(3));
    }

    /// The rows of an id in `events` and in `tags` as `columns` of each, in order.
    async fn body_rows(db: &TempDb, e: &Event, events: &str, tags: &str) -> Vec<String> {
        let sql = format!(
            "SELECT * FROM (SELECT {events} WHERE id = unhex(?) UNION ALL \
             SELECT {tags} WHERE id4 = unhex(?)) ORDER BY ALL"
        );
        let id = id_hex(e);
        let rows = db.clickhouse().query(&sql).bind(&id).bind(&id[..8]);
        rows.fetch_all().await.unwrap()
    }

    // Property: an `Unsure` copy of a stored id keeps the first insert day of the id in `events`, and its rows in
    // `tags`, at any level, also when the stored rows wait for a merge and when the id was made richer
    // before; at the stored level or below it, or of a lowered row, it changes no stored value. It adds 1 to `late` when
    // it is richer than the stored row, once with the other copies of the id in its epoch and over the attempts of that
    // epoch, which find the richer row that the first one left. A new id and one that a prune removed get the day of
    // the epoch and add nothing. Source of truth: docs/spec/data.md#events ("`ins` of a stored id"),
    // docs/spec/statistics.md#level-raise, rule 4, and the bodies that the test sent.
    #[tokio::test]
    async fn unsure_copy_keeps_first_day() {
        const DAY_MS: i64 = 86_400_000;
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 2).await;
        let mut w = db.writer().await;
        let mut ev = synthetic(10);
        for e in &mut ev {
            e.kind = bigbrotr_core::Kind(5);
            e.tags = vec![vec!["e".to_owned(), "target".to_owned()]];
            e.id = e.computed_id();
        }
        let epoch = |number: u64, copies: &[(usize, usize, Level, Seen)]| {
            let mut epoch = testkit::epoch(number);
            for &(i, relay, level, seen) in copies {
                epoch.push(known_copy_at(&ev[i], r[relay], 1, level), seen);
            }
            epoch
        };
        let mut first = epoch(
            1,
            &[
                (0, 0, Level::Lean, Seen::New),
                (1, 0, Level::Meta, Seen::New),
                (2, 0, Level::Full, Seen::New),
                (3, 0, Level::Lean, Seen::New),
                (4, 0, Level::Lean, Seen::New),
                (5, 0, Level::Full, Seen::New),
                (8, 0, Level::Lean, Seen::New),
                (9, 0, Level::Full, Seen::New),
            ],
        );
        testkit::seal(&mut first, SEAL_MS, W_MS);
        w.commit(&first).await.unwrap();
        db.postgres()
            .batch_execute(
                "INSERT INTO level_raise (tbl, kind, raised, state, rebuilt_at) VALUES \
                 ('deletion', 5, now(), 'done', now())",
            )
            .await
            .unwrap();
        // The id 5 as a prune leaves it.
        for (table, key) in [("events", "id"), ("tags", "id4")] {
            admin(
                &db,
                &format!(
                    "ALTER TABLE {table} DELETE WHERE {key} = substring(unhex('{}'), 1, length({key})) \
                     SETTINGS mutations_sync = 2",
                    id_hex(&ev[5])
                ),
            )
            .await;
        }
        db.lower(&ev[9].id).await;
        stop_merges(&db).await;
        let kept = async |e: &Event| {
            let row = "hex(toString(tuple(*, ver))) FROM events FINAL";
            body_rows(&db, e, row, "hex(toString(tuple(*))) FROM tags FINAL").await
        };
        let unchanged = [&ev[2], &ev[3], &ev[9]];
        let mut before = Vec::new();
        for e in unchanged {
            before.push(kept(e).await);
        }

        let mut second = epoch(
            2,
            &[
                (0, 0, Level::Full, Seen::Unsure),
                (1, 0, Level::Lean, Seen::Unsure),
                (2, 0, Level::Lean, Seen::Unsure),
                (3, 0, Level::Lean, Seen::Unsure),
                (4, 0, Level::Lean, Seen::New),
                (4, 1, Level::Full, Seen::Unsure),
                (5, 0, Level::Full, Seen::Unsure),
                (6, 0, Level::Full, Seen::Unsure),
                (7, 0, Level::Full, Seen::New),
                (8, 1, Level::Full, Seen::Unsure),
                (9, 0, Level::Full, Seen::Unsure),
            ],
        );
        second.push_stored(known_copy_at(&ev[8], r[0], 1, Level::Full), SEAL_DAY);
        testkit::seal(&mut second, SEAL_MS + DAY_MS, W_MS);
        let late = "SELECT late FROM level_raise";
        for step in ["events", "sightings", "batch"] {
            refuse(&db, step).await;
            assert!(w.commit(&second).await.is_err(), "{step}");
            assert_eq!(pg_count(&db, late).await, 0, "{step}");
            allow(&db, step).await;
        }
        w.commit(&second).await.unwrap();
        let added = pg_count(&db, late).await;
        // The rows of the id 1 at `meta` and at `lean` are not merged.
        let mut third = epoch(3, &[(1, 0, Level::Full, Seen::Unsure)]);
        testkit::seal(&mut third, SEAL_MS + 2 * DAY_MS, W_MS);
        w.commit(&third).await.unwrap();
        let added = (added, pg_count(&db, late).await);

        for merged in [false, true] {
            for (i, (level, day)) in [
                ("full", SEAL_DAY),
                ("full", SEAL_DAY),
                ("full", SEAL_DAY),
                ("lean", SEAL_DAY),
                ("full", SEAL_DAY),
                ("full", SEAL_DAY + 1),
                ("full", SEAL_DAY + 1),
                ("full", SEAL_DAY + 1),
                ("full", SEAL_DAY),
                ("meta", SEAL_DAY),
            ]
            .into_iter()
            .enumerate()
            {
                let days = "DISTINCT toString(ins) FROM events";
                let tags = "DISTINCT concat(toString(name), ' ', value) FROM tags";
                let day = day.to_string();
                assert_eq!(
                    body_rows(&db, &ev[i], days, tags).await,
                    [&day, "e target"],
                    "id {i}, merged: {merged}"
                );
                let row = "concat(toString(level), ' ', toString(ins)) FROM events FINAL";
                let kept = body_rows(&db, &ev[i], row, "'' FROM tags").await;
                assert_eq!(kept.last(), Some(&format!("{level} {day}")), "id {i}");
            }
            for (e, before) in unchanged.into_iter().zip(&before) {
                assert_eq!(&kept(e).await, before, "merged: {merged}");
            }
            for table in ["events", "tags"] {
                admin(&db, &format!("SYSTEM START MERGES {table}")).await;
                admin(&db, &format!("OPTIMIZE TABLE {table} FINAL")).await;
            }
        }
        assert_eq!(added, (4, 5));
    }

    /// The reads of the `Unsure` keys that the user `collect` started in this database (the fallback read with the level,
    /// docs/spec/collect.md#dedupe-map), as the admin user reads `system.query_log`; `n` must be there. A `QueryStart`
    /// row is logged before the answer, so a read that answered is never missing.
    async fn key_reads(db: &TempDb, n: usize) -> usize {
        db.query_log::<String>(
            "SELECT query_id FROM system.query_log WHERE current_database = ? AND endsWith(user, '_collect') \
             AND type = 'QueryStart' AND startsWith(query, 'SELECT id, max(level) AS level, min(ins) AS ins')",
            n,
        )
        .await
        .len()
    }

    /// The rows of `events` that repeat an id: with merges stopped, every body row written after the first of its id.
    async fn repeated_rows(db: &TempDb) -> u64 {
        ch_count(db, "SELECT toUInt64(count() - uniqExact(id)) FROM events").await
    }

    /// The rows that the transactions added to `repeats` for `events`.
    async fn events_repeats(db: &TempDb) -> i64 {
        pg_count(
            db,
            "SELECT coalesce(sum(rows), 0)::bigint FROM repeats WHERE tbl = 'events'",
        )
        .await
    }

    async fn stop_merges(db: &TempDb) {
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
    }

    // Property: a copy that came `Unsure` of an id that `events` holds at the same level or a richer one adds its
    // sighting and no row of a body, in `events` or in a table that has a row for each body, so no second arrival; one
    // that is richer than the stored row is written with the first insert day, and arrives again. The chain gives the totals since it started in `Ack::unsure`.
    // `Unsure` bodies of 3 stored keys and of 2 new ones, the two kinds in one epoch too. An epoch with no `Unsure` body
    // sends no read, each other one read. Source of truth: the copies sent here, the rows by SQL with the merges of
    // `events` stopped, and ClickHouse's own `system.query_log`.
    #[tokio::test]
    async fn stored_body_becomes_a_sighting() {
        let db = TempDb::without_fsync().await;
        stop_merges(&db).await;
        let r = relays(&db, 2).await;
        let events = synthetic(8);
        let (stored, new) = (&events[..3], &events[3..5]);
        let mut run = Run::start_hot(&db, CLOCK0, COLD_QUOTA_MAX, Hot::Every).await;
        let item =
            |e: &Event, relay, level, seen| Item::Copy(copy_at(e, r[relay], level), seen, permit());
        // The epochs, each with the copies it gets, and the totals after it: the ids of `events`, and the `Unsure`
        // copies of a stored one.
        type Copies<'a> = Vec<(&'a Event, Seen)>;
        let epochs: [(Copies<'_>, u64, u64); 5] = [
            (stored.iter().map(|e| (e, Seen::New)).collect(), 3, 0),
            (
                vec![(&stored[0], Seen::Unsure), (&new[0], Seen::Unsure)],
                4,
                1,
            ),
            (
                vec![(&stored[1], Seen::Unsure), (&stored[2], Seen::Unsure)],
                4,
                3,
            ),
            (vec![(&new[1], Seen::Unsure)], 5, 3),
            (vec![(&events[5], Seen::New)], 6, 3),
        ];
        let (mut reads, mut asked) = (0, 0);
        for (n, (copies, bodies, known)) in epochs.into_iter().enumerate() {
            let unsure = copies.iter().filter(|(_, s)| *s == Seen::Unsure).count();
            for (e, seen) in copies {
                let relay = usize::from(seen == Seen::Unsure);
                run.send(item(e, relay, Level::Full, seen)).await;
            }
            let ack = run.epoch().await;
            asked += u64::try_from(unsure).unwrap();
            let want = UnsureBodies {
                asked,
                known,
                repeated: 0,
            };
            assert_eq!(ack.unsure, want, "epoch {n}");
            for table in ["events", "by_arrival", "id_index", "by_time", "by_author"] {
                let rows = ch_count(&db, &format!("SELECT count() FROM {table}")).await;
                assert_eq!(rows, bodies, "{table} after epoch {n}");
            }
            let sightings = ch_count(&db, "SELECT count() FROM sightings").await;
            assert_eq!(sightings, bodies + known, "epoch {n}");
            assert_eq!(events_repeats(&db).await, 0, "epoch {n}");
            reads += usize::from(unsure > 0);
            assert_eq!(key_reads(&db, reads).await, reads, "epoch {n}");
        }
        // Richer than the stored row: the body is written over it.
        run.send(item(&events[6], 0, Level::Lean, Seen::New)).await;
        run.epoch().await;
        run.send(item(&events[6], 1, Level::Full, Seen::Unsure))
            .await;
        // The read of a later epoch is in the log: the epochs with no `Unsure` body logged none before it.
        let ack = run.epoch().await;
        assert_eq!((ack.unsure.known, ack.unsure.repeated), (3, 1));
        assert_eq!(repeated_rows(&db).await, 1);
        // The leaner body and the richer one are two arrivals.
        let arrivals = ch_count(&db, "SELECT count() FROM by_arrival").await;
        assert_eq!(arrivals, 8);
        assert_eq!(events_repeats(&db).await, 1);
        assert_eq!(key_reads(&db, reads + 1).await, reads + 1);
        let lean = "SELECT count() FROM events FINAL WHERE level != 'full'";
        assert_eq!(ch_count(&db, lean).await, 0);
        run.stop().await;
    }

    // Property: copies of one id in one epoch are one body row, counted once: two `Unsure` copies of a stored id add
    // 1; a `New` full copy and an `Unsure` lean copy of a stored id add 1 in either order (the row is unsure when one
    // copy is, whichever copy gives the row); two `Unsure` copies, or an `Unsure` and a `New` copy, of a new id add 0.
    // The copies are of a cold month, so they reach the epoch from a cold buffer. No id has a second row. Source of
    // truth: `events` by SQL with merges stopped, and the rule of docs/spec/data.md#events (one row per id).
    #[tokio::test]
    async fn unsure_copies_of_one_id_count_once() {
        let db = TempDb::without_fsync().await;
        stop_merges(&db).await;
        let r = relays(&db, 2).await;
        let ev = synthetic(5);
        // The clock of 2026-12: the month of `synthetic`, 2023-11, is cold.
        let mut run = Run::start(&db, CLOCK0, COLD_QUOTA_MAX).await;
        let item =
            |e: &Event, relay, level, seen| Item::Copy(copy_at(e, relay, level), seen, permit());
        for e in [&ev[0], &ev[1], &ev[2]] {
            run.send(item(e, r[0], Level::Full, Seen::New)).await;
        }
        // A cold buffer goes out once its first row waited 300 s.
        let ack = run.epoch_at(run.clock.now() + 301_000).await;
        assert_eq!((ack.unsure.known, repeated_rows(&db).await), (0, 0));
        for (e, relay, level, seen) in [
            (&ev[0], r[0], Level::Full, Seen::Unsure),
            (&ev[0], r[1], Level::Full, Seen::Unsure),
            (&ev[1], r[0], Level::Full, Seen::New),
            (&ev[1], r[1], Level::Lean, Seen::Unsure),
            (&ev[2], r[0], Level::Lean, Seen::Unsure),
            (&ev[2], r[1], Level::Full, Seen::New),
            (&ev[3], r[0], Level::Full, Seen::Unsure),
            (&ev[3], r[1], Level::Full, Seen::Unsure),
            (&ev[4], r[0], Level::Full, Seen::Unsure),
            (&ev[4], r[1], Level::Full, Seen::New),
        ] {
            run.send(item(e, relay, level, seen)).await;
        }
        run.settle().await;
        let cold = run.cold.borrow().relays.clone();
        assert!(r.iter().all(|r| cold.contains_key(r)), "{cold:?}");
        let ack = run.epoch_at(run.clock.now() + 301_000).await;
        assert_eq!((ack.unsure.known, repeated_rows(&db).await), (3, 0));
        run.send(item(&ev[0], r[0], Level::Full, Seen::Unsure))
            .await;
        let ack = run.epoch_at(run.clock.now() + 301_000).await;
        assert_eq!((ack.unsure.known, repeated_rows(&db).await), (4, 0));
        run.stop().await;
    }

    async fn admin(db: &TempDb, sql: &str) {
        db.clickhouse().query(sql).execute().await.unwrap();
    }

    // Property: the read of the `Unsure` keys of an epoch runs once, before any body of the epoch, and its answer holds
    // over the attempts of the epoch. As the user `collect` without SELECT on `events`, the one grant it needs, the
    // attempt fails before any body. An attempt that failed after the engine took its bodies is sent again with no
    // second read, so the rows that it left are not taken for stored ones: they go out again. Source of truth: the key
    // that the epoch before stored, `events` by SQL, and `system.query_log`.
    #[tokio::test]
    async fn unsure_read_once_before_any_body() {
        let db = TempDb::without_fsync().await;
        stop_merges(&db).await;
        let r = relays(&db, 1).await[0];
        let ev = synthetic(2);
        // 2023-12-08: a month after the month of `synthetic`.
        let december = synthetic_at(1, 1_702_000_000).remove(0);
        let mut w = db.writer().await;
        let mut first = testkit::epoch(1);
        first.push(copy(&ev[0], r, RECV0), Seen::New);
        testkit::seal(&mut first, SEAL_MS, W_MS);
        assert_eq!(w.commit(&first).await.unwrap().unsure.known, 0);
        let mut second = testkit::epoch(2);
        for e in [&ev[0], &ev[1], &december] {
            second.push(copy(e, r, RECV0), Seen::Unsure);
        }
        testkit::seal(&mut second, SEAL_MS, W_MS);
        let (name, collect) = (db.name(), db.user("collect"));
        admin(
            &db,
            &format!("REVOKE SELECT ON {name}.events FROM {collect}"),
        )
        .await;
        assert!(w.commit(&second).await.is_err());
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 1);
        admin(&db, &format!("GRANT SELECT ON {name}.events TO {collect}")).await;
        // The bodies land; the next step of the chain is refused.
        admin(
            &db,
            "ALTER TABLE sightings ADD CONSTRAINT none CHECK relay < 0",
        )
        .await;
        assert!(w.commit(&second).await.is_err());
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 3);
        admin(&db, "ALTER TABLE sightings DROP CONSTRAINT none").await;
        assert_eq!(w.commit(&second).await.unwrap().unsure.known, 1);
        assert_eq!(key_reads(&db, 1).await, 1);
    }

    // Property: `seen` holds each acknowledged epoch once: the bodies whose id no epoch before stored,
    // and each relay with a sighting. A richer body of a stored id, of a refetch (`push_stored`) or of an `Unsure`
    // copy, is written and is no new event. An epoch whose transaction failed after its rows were on disk, and one sent
    // again after its acknowledgement, count once; a writer that opens later goes on from the stored values. The next
    // day moves the count of the day, and a day before it (the clock was set back) starts both again. Source of truth:
    // the copies written here, by hand, and docs/spec/data.md#postgresql (`seen`).
    #[tokio::test]
    async fn seen_counts_each_epoch_once() {
        use bigbrotr_store::pg::rows::seen;

        const DAY_MS: i64 = 86_400_000;
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let ev = synthetic(5);
        let epoch = |n: u64, at_ms: i64, copies: &[(usize, usize, Seen)]| {
            let mut e = testkit::epoch(n);
            for &(event, relay, seen) in copies {
                e.push(copy_at(&ev[event], r[relay], Level::Lean), seen);
            }
            testkit::seal(&mut e, at_ms, at_ms);
            e
        };
        // The counts, the relays, and the new events of the day of `at_ms` and of the day before it.
        let read = async |at_ms: i64| {
            let s = seen::read(db.postgres()).await.unwrap().unwrap();
            let day = at_ms.div_euclid(DAY_MS);
            let days = [s.events_of(day), s.events_of(day - 1), s.events_of(day + 1)];
            let since = s.since.duration_since(std::time::UNIX_EPOCH).unwrap();
            assert_eq!(since, Duration::from_millis(SEAL_MS.cast_unsigned()));
            (s.events, s.relays, days)
        };
        assert_eq!(seen::read(db.postgres()).await.unwrap(), None);

        let mut w = db.writer().await;
        let first = epoch(
            1,
            SEAL_MS,
            &[(0, 0, Seen::New), (0, 1, Seen::New), (1, 0, Seen::New)],
        );
        w.commit(&first).await.unwrap();
        assert_eq!(read(SEAL_MS).await, (2, 2, [2, 0, 0]));

        // One stored id and one new id; the ClickHouse rows land and the transaction fails once.
        let second = epoch(2, SEAL_MS, &[(0, 2, Seen::Unsure), (2, 0, Seen::Unsure)]);
        db.refuse_insert_postgres("batch").await;
        assert!(w.commit(&second).await.is_err());
        assert_eq!(read(SEAL_MS).await, (2, 2, [2, 0, 0]));
        db.allow_insert_postgres("batch").await;
        for _ in 0..2 {
            w.commit(&second).await.unwrap();
            assert_eq!(read(SEAL_MS).await, (3, 3, [3, 0, 0]));
        }
        drop(w);

        let mut w = db.writer().await;
        let next = SEAL_MS + DAY_MS;
        w.commit(&epoch(3, next, &[(3, 1, Seen::New)]))
            .await
            .unwrap();
        assert_eq!(read(next).await, (4, 3, [1, 3, 0]));

        let mut raised = testkit::epoch(4);
        raised.push_stored(copy_at(&ev[1], r[0], Level::Full), SEAL_DAY);
        raised.push(copy_at(&ev[0], r[0], Level::Full), Seen::Unsure);
        testkit::seal(&mut raised, next, next);
        w.commit(&raised).await.unwrap();
        let full =
            format!("SELECT count() FROM events FINAL WHERE level = 'full' AND ins = {SEAL_DAY}");
        assert_eq!(ch_count(&db, &full).await, 2);
        assert_eq!(read(next).await, (4, 3, [1, 3, 0]));

        w.commit(&epoch(5, next + DAY_MS, &[])).await.unwrap();
        assert_eq!(read(next + DAY_MS).await, (4, 3, [0, 1, 0]));
        w.commit(&epoch(6, SEAL_MS, &[(4, 0, Seen::New)]))
            .await
            .unwrap();
        assert_eq!(read(SEAL_MS).await, (5, 3, [1, 0, 0]));
        w.commit(&epoch(7, SEAL_MS + 9 * DAY_MS, &[]))
            .await
            .unwrap();
        assert_eq!(read(SEAL_MS + 9 * DAY_MS).await, (5, 3, [0, 0, 0]));
    }

    // Property: the list of the relays with a sighting is written only for a relay that it lacks: not by an epoch of
    // known relays, also the first one after a start; a new relay is added to it. Source of truth: the place of the list
    // on disk (`pg_column_toast_chunk_id`: PostgreSQL gives a list that it writes again a new one), and the row by SQL.
    #[tokio::test]
    async fn known_relays_leave_the_list_as_it_is() {
        let db = TempDb::without_fsync().await;
        let r = relays(&db, 3).await;
        let ev = synthetic(4);
        let list = async || -> (u32, i32) {
            let sql = "SELECT pg_column_toast_chunk_id(relays), cardinality(relays) FROM seen WHERE lane = 'live'";
            let row = db.postgres().query_one(sql, &[]).await.unwrap();
            (row.get(0), row.get(1))
        };
        let commit = async |w: &mut bigbrotr_store::writer::Writer, n: usize, relay: RelayId| {
            let mut e = testkit::epoch(u64::try_from(n).unwrap());
            e.push(copy_at(&ev[n], relay, Level::Lean), Seen::New);
            testkit::seal(&mut e, SEAL_MS, SEAL_MS);
            w.commit(&e).await.unwrap();
        };
        let mut w = db.writer().await;
        commit(&mut w, 1, r[0]).await;
        drop(w);
        // long enough to be stored beside the row: both relays of the next epochs, and 5,000 others
        let known = format!(
            "UPDATE seen SET relays = ARRAY[{}, {}] || ARRAY(SELECT generate_series(100000, 104999)) WHERE lane = 'live'",
            r[0].0, r[1].0
        );
        db.postgres().batch_execute(&known).await.unwrap();
        let before = list().await;
        assert_eq!(before.1, 5_002);

        let mut w = db.writer().await;
        commit(&mut w, 2, r[1]).await;
        assert_eq!(list().await, before);
        commit(&mut w, 3, r[2]).await;
        let after = list().await;
        assert!(after.0 != before.0 && after.1 == 5_003, "{after:?}");
    }

    // Property: a repeat across epochs leaves the later epoch, also when its copy came while the earlier epoch
    // was in flight with its `events` step not done: the read of an epoch runs at its commit, after the epoch before
    // is acknowledged. Source of truth: `events` by SQL with merges stopped.
    #[tokio::test]
    async fn unsure_repeat_across_epochs_in_flight() {
        let db = TempDb::without_fsync().await;
        stop_merges(&db).await;
        let r = relays(&db, 1).await[0];
        let e = &synthetic(1)[0];
        let mut run = Run::start_hot(&db, CLOCK0, COLD_QUOTA_MAX, Hot::Every).await;
        let mut running = run.running.take().unwrap();
        db.revoke_insert("events").await;
        run.send(Item::Copy(copy(e, r, RECV0), Seen::Unsure, permit()))
            .await;
        let due = run.deadline().await;
        run.clock.set(due);
        running.wait_for(Option::is_some).await.unwrap();
        // The first epoch is in flight, its `events` insert refused: the second copy goes into the next epoch.
        run.send(Item::Copy(copy(e, r, RECV0), Seen::Unsure, permit()))
            .await;
        run.settle().await;
        assert_eq!(ch_count(&db, "SELECT count() FROM events").await, 0);
        db.grant_insert("events").await;
        let want = run.number(due);
        let first = run
            .acks
            .wait_for(|a| a.is_some_and(|a| a.epoch == want))
            .await
            .unwrap()
            .unwrap();
        run.last = want;
        assert_eq!(first.unsure.known, 0);
        assert_eq!(run.epoch().await.unsure.known, 1);
        assert_eq!(repeated_rows(&db).await, 0);
        run.stop().await;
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

    // Property: an `events` or `by_arrival` INSERT with its chain id whose client died still runs on the server, and the
    // start of the next process stops it: `chain_inserts_running` is 1 before `stop_earlier_inserts`; when it returns, the admin
    // user finds that insert in `system.processes` no more, and no row of it is in its table. Not `chain_inserts_running`
    // after the stop: it also counts the stop's own `SELECT 1`, which the server lists until a moment after its answer
    // (`earlier_running`). Source of truth: the id built here from the token read by SQL, `system.processes` as the
    // admin user, and docs/spec/data.md#writer-stopped (the server goes on with an INSERT after its client dies). The
    // insert of 400,000 rows is held by the engine for a known time (one sleep per block of 1,000 rows), never by its
    // size, so its run is no race.
    #[tokio::test]
    async fn earlier_insert_cancelled_at_start() {
        let db = TempDb::without_fsync().await;
        for (table, rows) in [
            (
                "events",
                "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
                 SELECT 1, SHA256('author'), 1700000000 + number, SHA256(toString(number)), \
                 toFixedString('', 64), [], '', 0, 'meta', 20796",
            ),
            (
                "by_arrival",
                "INSERT INTO by_arrival SELECT 1, substring(SHA256(toString(number)), 1, 8), 1, number, 'zzzz'",
            ),
        ] {
            let id = chain_id(&db, table, &token(&db).await);
            let ch = db.clickhouse_as("collect");
            let insert = tokio::spawn({
                let id = id.clone();
                async move {
                    ch.query(&format!(
                        "{rows} FROM numbers(400000) WHERE sleepEachRow(0.0001) = 0 SETTINGS max_block_size = 1000"
                    ))
                    .with_setting("query_id", id)
                    .execute()
                    .await
                }
            });
            until_running(&db, &id, &insert).await;
            // The client dies: its connection closes, and the server goes on with the insert.
            insert.abort();
            assert!(insert.await.unwrap_err().is_cancelled());
            assert_eq!(earlier_running(&db, &id).await, 1, "{table}");
            let running = db.store_as("collect").await.chain_inserts_running().await;
            assert!(running.unwrap() >= 1, "{table}");

            db.writer().await.stop_earlier_inserts().await.unwrap();
            assert_eq!(earlier_running(&db, &id).await, 0, "{table}");
            let rows = ch_count(&db, &format!("SELECT count() FROM {table}")).await;
            assert_eq!(rows, 0, "{table}");
        }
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
    // inserts run, and `marked_day` holds the day of n. The inserts of relays, by_arrival, events, sightings and
    // sessions carry the chain id of their table; the inserts of the four other locators carry none. What a view writes
    // belongs to the insert of its table: `collect_span` is in the insert of sessions, under its id, and has none of its
    // own. Source of truth: a materialized view of `id_index` into a PostgreSQL table that a second session of this test
    // holds locked, so each `id_index` insert waits on that lock until the test ends the session, never on a clock (an
    // insert delay of the table runs out under load, and KILL does not end it); `system.processes`, `system.query_log`
    // and `pg_stat_activity` as the admin user, the ids built here, and the marks read by SQL. The hang guard of each
    // commit fails a writer that waits for the held insert of the epoch before.
    #[tokio::test]
    async fn skipped_locator_runs_beside_next_epoch() {
        use bigbrotr_store::pg::rows::marked_day::{self, Locator};
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let release = hold_inserts(&db, "id_index", "1").await;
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

        let ch = db.clickhouse();
        ch.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
        let ids: Vec<(String, String)> = ch
            .query(&format!(
                "SELECT DISTINCT {INSERT_INTO}, query_id FROM system.query_log \
                 WHERE current_database = currentDatabase() AND endsWith(user, '_collect') AND query_kind = 'Insert' \
                 AND type = 'QueryStart'"
            ))
            .fetch_all()
            .await
            .unwrap();
        for (table, id) in &ids {
            if [
                "hosts",
                "relays",
                "by_arrival",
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
                "by_arrival",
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
            hold(db.clickhouse_as(&db.reader().await), &public),
            hold(db.clickhouse_as(&db.reader().await), &wrong),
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

        let reader = db.clickhouse_as(&db.reader().await);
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
        let held = hold(db.clickhouse_as(&db.reader().await), &id);
        until_running(&db, &id, &held).await;
        // `collect` reads the id of a query of another user: the whole id counts, whoever runs it.
        let collect = db.store_as("collect").await;
        assert_eq!(collect.chain_inserts_running().await.unwrap(), 1);

        let relays = relays(&db, 2).await;
        let epoch = walk(1, &synthetic(20), &relays, 1_000);
        let mut w = db.writer().await;
        let e = w.stop_earlier_inserts().await.unwrap_err();
        assert!(
            matches!(
                e,
                bigbrotr_store::Error::ChainHeld {
                    table: "events",
                    form: "chain"
                }
            ),
            "{e}"
        );
        assert!(e.to_string().contains("events"), "{e}");
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(e.exit_code(), 1);
        let e = w.commit(&epoch).await.unwrap_err();
        assert!(
            matches!(
                e,
                bigbrotr_store::Error::ChainHeld {
                    table: "events",
                    form: "chain"
                }
            ),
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
            matches!(
                e,
                bigbrotr_store::Error::ChainHeld {
                    table: "sightings",
                    form: "chain"
                }
            ),
            "{e}"
        );
        assert!(!has_token(&e, &token), "the error holds the token");
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 0);

        kill(&db, &id).await;
        assert!(held.await.unwrap().is_err());
        w.commit(&epoch).await.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }

    /// `n` events in each of `months` months from 2023-01-01 plus `shift` seconds on. Each start is 31 days after the
    /// one before, so with a shift under a day the drift stays under 28 days and no month is skipped.
    fn months(months: u64, n: usize, shift: u64) -> Vec<Event> {
        (0..months)
            .flat_map(|m| {
                bigbrotr_replay::fixtures::synthetic_at(n, 1_672_531_200 + shift + m * 31 * 86_400)
            })
            .collect()
    }

    // Property: epochs whose bodies span 40 months, committed one after another by one writer with no retry, are each
    // acknowledged by their first `commit`: the server lists an answered insert until a moment after its answer
    // (#1518), and the insert of the next epoch carries the same chain id. Source of truth: the batch rows and the
    // months of `events`, read by SQL.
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
        let sql = "SELECT count() FROM system.processes WHERE current_database = ? AND endsWith(user, '_collect') \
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
            matches!(
                e,
                bigbrotr_store::Error::ChainHeld {
                    table: "sightings",
                    form: "chain"
                }
            ),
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
        let (_, done) =
            commit_beside_held(&db, db.clickhouse_as(&db.reader().await), &id, w, epoch(4)).await;
        done.unwrap();
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 4);
    }

    // Property: a writer of collect that lost its lock session while it waited at code 216 sends nothing more: once
    // the held id goes, its request on the lock session fails (or, when it saw the end first, its new session finds the
    // token of the other collect: `CollectFenced`), and no sighting of that epoch is written. So a live insert of
    // another writer with the id stops this one, and the wait never lets a writer without the lock go on. Source of
    // truth: `pg_terminate_backend`, the lock taken here by a second store, and `sightings` and the batch rows read by
    // SQL.
    #[tokio::test]
    async fn lost_lock_in_the_wait_sends_nothing() {
        let db = TempDb::without_fsync().await;
        let token = token(&db).await;
        let id = chain_id(&db, "sightings", &token);
        let relays = relays(&db, 2).await;
        let collect = db.store_as("collect").await;
        let mut a = collect
            .collect_writers(collect.collect_lock().await.unwrap())
            .await
            .unwrap()
            .live;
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

        // The request on the ended session fails, or the writer already saw the end and its new session is fenced.
        let e = task.await.unwrap().unwrap_err();
        assert!(
            matches!(e, bigbrotr_store::Error::CollectFenced)
                || matches!(&e, bigbrotr_store::Error::Postgres { at, .. } if at == "prove the collect lock"),
            "{e}"
        );
        assert_eq!(ch_count(&db, "SELECT count() FROM sightings").await, 20);
        assert_eq!(pg_count(&db, "SELECT count(*) FROM batch").await, 1);
    }
}
