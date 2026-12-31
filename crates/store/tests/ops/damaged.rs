//! A restore of a damaged backup (docs/spec/deploy.md#restore, "A damaged backup"), from the service s3 of compose.yaml.
//! A is the pair of the backup, B an empty pair. The truths: the rows of A, the bytes that the test changes at the
//! target, `bb.presence_of` of B and the invariants of its `doctor`.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;
use std::time::{Duration, SystemTime};

use bigbrotr_core::{Event, RelayId, Window};
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::Error;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::run;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::prune::{self, Action};
use bigbrotr_store::ops::restore::{self, RestoreDoc};
use bigbrotr_store::ops::{Hooks, OpsReport, doctor};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{BlockAck, Checkpoint};

use super::backup::{DEC, NOV, clean, entry, manifest, plan, start, target};
use super::prune::{audited, canon_loader, confirmed, import, import_block, presence_as};
use super::rebuild::commit;
use super::restore::{
    KEPT, OF_ROWS, SPANS_KEPT, SPANS_OF_ROWS, changed, onto, read_times, rebuilt, seeded, spans,
};

/// The insert day of the second batch of `two_backups`: the one after that of `seeded`.
const NEXT_DAY: i32 = 20_798;

/// A record of 20 signed events in each of 2024-11 and 2024-12, each from two relays, with a removal of the second event
/// of 2024-11: `seeded` without the rows of the tables that no damage here concerns.
async fn two_months() -> TempDb {
    let a = TempDb::new().await;
    let mut events = synthetic_at(20, NOV + 1_000);
    events.extend(synthetic_at(20, DEC + 1_000));
    let (relays, _) = super::record(&a, &events).await;
    audited(&a, relays[0], &[(&events[1], 1)]).await;
    let all = "INSERT INTO config_log (at, config_hash, provenance, levels) \
               VALUES (now64(3) - 86400 * 400, '', 'all', '{}')";
    a.clickhouse().query(all).execute().await.unwrap();
    changed(&a).await;
    a
}

/// A with its two backups: A has 20 events in 2024-11 and 20 in 2024-12, and 10 more of 2024-11 come between the two, so the second backup holds that month as an increment on the first one. Returns the 10 events too.
async fn two_backups(target: &Target, a: &TempDb) -> (String, String, Vec<Event>) {
    let at = start();
    let first = run(a.store(), target, plan(at)).await.unwrap().id;
    let more = synthetic_at(10, NOV + 500_000);
    commit(a, 2, &more, NEXT_DAY).await;
    super::clean_stop(a).await;
    let second = run(a.store(), target, plan(at + 60)).await.unwrap().id;
    (first, second, more)
}

/// Of each partition of each table of the record on `db`: its rows and a hash of them, repeat rows as one.
async fn content(db: &TempDb, m: &Manifest) -> BTreeMap<(String, String), (u64, u64)> {
    let mut out = BTreeMap::new();
    for e in &m.tables {
        let of: (u64, u64) = db
            .clickhouse()
            .query(&format!(
                "SELECT count(), sum(cityHash64(toString(tuple(*)))) FROM (SELECT DISTINCT * FROM `{}` \
                 WHERE _partition_id = ?)",
                e.table
            ))
            .bind(&e.partition)
            .fetch_one()
            .await
            .unwrap();
        out.insert((e.table.clone(), e.partition.clone()), of);
    }
    out
}

async fn rows(db: &TempDb, table: &str, month: &str) -> u64 {
    db.clickhouse()
        .query(&format!(
            "SELECT uniqExact(created_at, id) FROM {table} WHERE _partition_id = ?"
        ))
        .bind(month)
        .fetch_one()
        .await
        .unwrap()
}

/// The largest data file of a part in `piece`.
async fn data_file(target: &Target, piece: &str) -> String {
    let files = target.files(piece).await.unwrap();
    let of_parts = files.into_iter().filter(|(p, _)| p.ends_with(".bin"));
    of_parts.max_by_key(|(_, size)| *size).unwrap().0
}

/// The first event of each `events`, as every relay of B answers it: the words of `bb.presence_of` and their reasons.
async fn answers(db: &TempDb, e: &Event) -> BTreeSet<(String, String)> {
    let now: i64 = db
        .clickhouse()
        .query("SELECT toUnixTimestamp64Milli(now64(3)) + 1000 + 86400000 * 365")
        .fetch_one()
        .await
        .unwrap();
    // The engines of a restore have the users of the installation, not those of a test.
    let all = presence_as(db.clickhouse(), db, e, now).await;
    assert!(!all.is_empty());
    all.into_iter().map(|(_, word, why)| (word, why)).collect()
}

fn one(word: &str, why: &str) -> BTreeSet<(String, String)> {
    BTreeSet::from([(word.to_owned(), why.to_owned())])
}

/// What the document says of the damage: table, partition, words, the step or the lack, and the backup in its place.
fn said(doc: &RestoreDoc) -> Vec<(&str, &str, &str, Option<&str>)> {
    doc.damaged
        .iter()
        .map(|d| {
            (
                d.table.as_str(),
                d.partition.as_str(),
                d.name.as_str(),
                d.instead.as_deref(),
            )
        })
        .collect()
}

// Property (docs/spec/deploy.md#restore, "A damaged backup"): a month that is damaged costs that month and no other. A
// changed byte in `sightings`, a changed byte in `events`, a base that is gone and a file that is cut each name the
// month in the document, which exits 3, and in `backup_proof`, so the next backup copies it whole; the newest older
// piece that passes stands in its place, else the month is empty; every other month of every table is equal to the
// source. The answer for the month is "unknown, not asked" for each relay, never "absent" and never an event without
// its body, while the month beside it answers as before; no invariant of `doctor` is broken, and every body that came
// back stays, also one that lost its sightings. No relay is read at a time at which A did not read it. The plan names a
// lack and not a changed byte. Source of truth: the rows of A, the bytes changed here, the events written here,
// `bb.presence_of`. Red: remove `files::damage` and the `CHECK TABLE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_bad_partition() {
    let a = two_months().await;
    let target = target(&a).await;
    let (first, second, more) = two_backups(&target, &a).await;
    let m = manifest(&target, &second).await;
    let (events, sightings) = (
        entry(&m, "events", "202411").clone(),
        entry(&m, "sightings", "202411").clone(),
    );
    assert_eq!((events.chain.len(), sightings.chain.len()), (1, 1));
    let source = content(&a, &m).await;
    let old = synthetic_at(20, NOV + 1_000);
    let quiet = synthetic_at(20, DEC + 1_000);

    // What is damaged, whether a listing shows it, the backup in its place, and the events and the events with a
    // sighting that the month has after it.
    for (what, table, seen, instead, bodies, sighted) in [
        ("byte of the base", "sightings", false, None, 30, 0),
        (
            "byte of the increment",
            "events",
            false,
            Some(first.as_str()),
            20,
            20,
        ),
        ("the base", "events", true, None, 0, 0),
        (
            "end of the increment",
            "events",
            true,
            Some(first.as_str()),
            20,
            20,
        ),
    ] {
        let e = if table == "events" {
            &events
        } else {
            &sightings
        };
        let kept: Vec<(String, Vec<u8>)> = match what {
            "the base" => {
                let mut kept = Vec::new();
                for path in target.files(&e.chain[0]).await.unwrap().into_keys() {
                    kept.push((path.clone(), target.get(&path).await.unwrap().unwrap()));
                }
                target.remove(&e.chain[0]).await.unwrap();
                kept
            }
            _ => {
                let piece = if what.ends_with("base") {
                    &e.chain[0]
                } else {
                    &e.piece
                };
                let path = data_file(&target, piece).await;
                let bytes = target.get(&path).await.unwrap().unwrap();
                let mut bad = bytes.clone();
                match what {
                    "end of the increment" => bad.truncate(bytes.len() - 9),
                    _ => bad[bytes.len() / 2] ^= 0x20,
                }
                target.put(&path, bad).await.unwrap();
                vec![(path, bytes)]
            }
        };
        let b = TempDb::unmigrated().await;
        let shown = restore::plan(b.store(), &target, &second, None)
            .await
            .unwrap();
        assert_eq!(
            (shown.ok, shown.damaged.len()),
            (!seen, usize::from(seen)),
            "{what}"
        );

        let doc = onto(&b, &target, &second).await.unwrap();
        assert_eq!(
            said(&doc),
            [(table, "202411", "November 2024", instead)],
            "{what}: {doc:?}"
        );
        assert!(!doc.ok && doc.scrub.ok, "{what}: {doc:?}");
        assert_eq!(OpsReport::Restore(Box::new(doc)).exit_code(), 3);

        let mut got = content(&b, &m).await;
        let mut want = source.clone();
        for changed in ["events", "sightings", "transitions", "prune_kept"] {
            let key = (changed.to_owned(), "202411".to_owned());
            assert_eq!(got.remove(&key).is_some(), want.remove(&key).is_some());
        }
        // The coverage of the month is out (below).
        for of in [&mut got, &mut want] {
            of.remove(&("sessions".to_owned(), "all".to_owned()))
                .unwrap();
        }
        assert_eq!(got, want, "{what}");
        assert_eq!(
            (
                rows(&b, "events", "202411").await,
                rows(&b, "sightings", "202411").await
            ),
            (bodies, sighted),
            "{what}"
        );
        // A count with no condition is this number: the events of the lost month are not in it.
        let stored = seen::stored(b.postgres()).await.unwrap();
        assert_eq!(stored, Some(20 + bodies), "{what}");
        // The removal of an event whose body is back is there, and of no other.
        let removed = rows(&b, "transitions", "202411").await;
        assert_eq!(removed, u64::from(bodies > 0), "{what}");
        let unsighted: u64 = b
            .clickhouse()
            .query(
                "SELECT count() FROM prune_kept FINAL \
                 WHERE (created_at, id) IN (SELECT created_at, id FROM events WHERE _partition_id = '202411')",
            )
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(unsighted, bodies - sighted, "{what}");

        // No written window of a relay holds a second of the month, and history has the month to ask of each.
        let coverage = b.store().coverage(SystemTime::now()).await.unwrap();
        let sql = "SELECT DISTINCT relay FROM sessions ORDER BY relay";
        let relays: Vec<u32> = b.clickhouse().query(sql).fetch_all().await.unwrap();
        assert_eq!(relays.len(), 2);
        for relay in relays {
            let of = coverage.of(RelayId(relay), []);
            let covered = of.covered(None);
            assert!(
                covered.iter().all(|w| w.t_to <= NOV || w.t_from >= DEC),
                "{relay}"
            );
            assert!(
                covered.iter().any(|w| w.t_from == DEC),
                "{what}: {relay} {covered:?}"
            );
            let lost = Window {
                t_from: NOV,
                t_to: DEC,
            };
            assert_eq!(of.recovered, [lost], "{what}: {relay}");
        }
        // The rows that ask the month again are no read of a relay.
        assert_eq!(
            read_times(&b, KEPT).await,
            read_times(&a, OF_ROWS).await,
            "{what}"
        );
        // The windows that a count takes are those of the rows after the loss.
        let windows = spans(&b, SPANS_KEPT).await;
        assert!(!windows.is_empty());
        assert_eq!(windows, spans(&b, SPANS_OF_ROWS).await, "{what}");
        assert!(
            windows
                .iter()
                .all(|&(_, _, t_from, t_to, _)| t_to <= NOV || t_from >= DEC),
            "{what}: {windows:?}"
        );

        let proof: (String, bool) = {
            let sql = "SELECT detail, chain_bad FROM backup_proof WHERE tbl = $1 AND partition = '202411'";
            let row = b.postgres().query_one(sql, &[&table]).await.unwrap();
            (row.get(0), row.get(1))
        };
        assert!(proof.1, "{what}: {proof:?}");
        if !seen {
            assert!(proof.0.starts_with("file: "), "{what}: {proof:?}");
        }

        let every_day = doctor::Args {
            full: true,
            ..doctor::Args::waiting(Duration::ZERO)
        };
        let healthy = doctor::run_with(b.store(), every_day).await.unwrap();
        assert!(healthy.ok, "{what}: {healthy:?}");

        rebuilt(&b, Locator::IdIndex).await;
        canon_loader(&b).await;
        assert_eq!(answers(&b, &quiet[0]).await, one("served", ""), "{what}");
        // An event of the month that A has from one relay alone: the other one was asked and did not have it.
        if bodies == 30 {
            assert_eq!(
                answers(&b, &more[0]).await,
                one("unknown", "not_asked"),
                "{what}"
            );
            assert_eq!(
                answers(&b, &old[0]).await,
                one("unknown", "not_asked"),
                "{what}"
            );
        } else if bodies == 20 {
            assert_eq!(answers(&b, &old[0]).await, one("served", ""), "{what}");
        }
        for (path, bytes) in kept {
            target.put(&path, bytes).await.unwrap();
        }
    }
    clean(&target).await;
}

/// The number of `status`, the events of the record, each once, and `args.events` of each row `recount`, oldest first.
async fn counts(db: &TempDb) -> (Option<u64>, u64, Vec<i64>) {
    let sql = "SELECT uniqExact(id) FROM events";
    let events = db.clickhouse().query(sql).fetch_one().await.unwrap();
    let sql = "SELECT (args ->> 'events')::bigint FROM job WHERE name = 'recount' ORDER BY id";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    (
        seen::stored(db.postgres()).await.unwrap(),
        events,
        rows.iter().map(|r| r.get(0)).collect(),
    )
}

// Property (docs/spec/data.md#recount): after each of three restores in a row the number of `status` is that of the
// record, with one row `recount` for each restore that found a difference and the rows of the earlier ones in the
// backup: a backup whose copy of PostgreSQL is of a time before the first event, one that lost a month, and one with
// nothing to correct. Between them the number grows by the new events, those of the lost month too. Source of truth: the
// ids of `events`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_restore_counts_once() {
    let a = two_months().await;
    assert_eq!(counts(&a).await, (Some(40), 40, vec![]));
    let sql = "DELETE FROM seen";
    a.postgres().execute(sql, &[]).await.unwrap();
    assert_eq!(counts(&a).await, (None, 40, vec![]));
    let of_a = target(&a).await;
    let id = run(a.store(), &of_a, plan(start())).await.unwrap().id;
    let b = TempDb::unmigrated().await;
    onto(&b, &of_a, &id).await.unwrap();
    assert_eq!(counts(&b).await, (Some(40), 40, vec![40]));

    let more = synthetic_at(10, NOV + 500_000);
    commit(&b, 2, &more, NEXT_DAY).await;
    assert_eq!(counts(&b).await, (Some(50), 50, vec![40]));
    super::clean_stop(&b).await;
    let of_b = target(&b).await;
    let id = run(b.store(), &of_b, plan(start())).await.unwrap().id;
    let m = manifest(&of_b, &id).await;
    let piece = &entry(&m, "events", "202411").piece;
    of_b.remove(piece).await.unwrap();
    let c = TempDb::unmigrated().await;
    let doc = onto(&c, &of_b, &id).await.unwrap();
    assert_eq!(said(&doc), [("events", "202411", "November 2024", None)]);
    assert_eq!(counts(&c).await, (Some(20), 20, vec![40, -30]));

    let mut lost = synthetic_at(20, NOV + 1_000);
    lost.extend(more);
    commit(&c, 3, &lost, NEXT_DAY).await;
    assert_eq!(counts(&c).await, (Some(50), 50, vec![40, -30]));
    super::clean_stop(&c).await;
    let of_c = target(&c).await;
    let id = run(c.store(), &of_c, plan(start())).await.unwrap().id;
    let d = TempDb::unmigrated().await;
    assert!(onto(&d, &of_c, &id).await.unwrap().ok);
    assert_eq!(counts(&d).await, (Some(50), 50, vec![40, -30]));
    for target in [of_a, of_b, of_c] {
        clean(&target).await;
    }
}

/// The events that an import counts as new, in the checkpoint of its job row, as `bigbrotr import` writes them.
fn counted(ack: &BlockAck) -> Checkpoint {
    Checkpoint::from_iter([
        ("started_ms".to_owned(), 1.into()),
        ("events".to_owned(), serde_json::json!({ "new": ack.new })),
    ])
}

// Property (docs/spec/data.md#recount): `prune --import` takes the events that went out of the number of `status`, and
// not those that the import had counted: 4 of its 10 events are of the month that the restore lost, and one of the
// others came from collect too, so it stays. The number is that of the record after each step, the dry run changes
// nothing, a second prune neither, and the next import of the same events adds each once. Source of truth: the ids of
// `events`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undone_import_counts_what_went() {
    let a = two_months().await;
    a.make_views().await;
    let relay = RelayId(1);
    let run_2 = NonZeroU16::new(2).unwrap();
    let mut brought = synthetic_at(4, NOV + 300_000);
    brought.extend(synthetic_at(6, DEC + 300_000));
    let mut writer = import(&a, a.store(), run_2).await;
    let block = import_block(&brought, relay);
    let ack = Box::pin(writer.block(block, counted)).await.unwrap();
    assert_eq!(ack.new, 10);
    writer.finish().await.unwrap();
    let mut epoch = testkit::epoch(3);
    epoch.push(
        super::copy(&brought[9], relay, super::SEAL_MS + 1_000),
        Seen::Known { sig8: None },
    );
    testkit::seal(&mut epoch, super::SEAL_MS + 2_000, super::W_MS + 2_000);
    a.writer().await.commit(&epoch).await.unwrap();
    assert_eq!(counts(&a).await, (Some(50), 50, vec![]));
    super::clean_stop(&a).await;
    let target = target(&a).await;
    let id = run(a.store(), &target, plan(start())).await.unwrap().id;
    let m = manifest(&target, &id).await;
    let piece = &entry(&m, "events", "202411").piece;
    target.remove(piece).await.unwrap();
    let b = TempDb::unmigrated().await;
    onto(&b, &target, &id).await.unwrap();
    assert_eq!(counts(&b).await, (Some(26), 26, vec![-24]));

    // On the record with every event, and on the one that lost a month.
    for (db, went, left, rows) in [(&a, 9, 41, vec![1]), (&b, 5, 21, vec![-24, 5])] {
        let action = || Action::Import(run_2);
        let shown = prune::apply(db.store(), action(), None, true)
            .await
            .unwrap();
        assert_eq!(shown.events, Some(went));
        assert_eq!(counts(db).await.0, Some(left + went));
        let doc = confirmed(db.store(), action()).await;
        assert_eq!(doc.events, Some(went));
        assert_eq!(counts(db).await, (Some(left), left, rows.clone()));
        confirmed(db.store(), action()).await;
        assert_eq!(counts(db).await, (Some(left), left, rows.clone()));
        let run_3 = NonZeroU16::new(3).unwrap();
        let mut writer = import(db, db.store(), run_3).await;
        let block = import_block(&brought, relay);
        let ack = Box::pin(writer.block(block, counted)).await.unwrap();
        writer.finish().await.unwrap();
        assert_eq!(counts(db).await, (Some(left + ack.new), left + 9, rows));
    }
    clean(&target).await;
}

// Property (docs/spec/data.md#recount): a `prune --import` that stops after its events went, and goes on later, takes each
// of them once out of the number of `status`: also when collect gets 3 of the 10 again before it goes on, and when it
// stops a second time at its last writes. Source of truth: the ids of `events`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undone_import_that_stops_counts_once() {
    let mut found = Vec::new();
    for (back, stops_again) in [(3, false), (0, true), (3, true)] {
        let db = two_months().await;
        db.make_views().await;
        let run_2 = NonZeroU16::new(2).unwrap();
        let mut brought = synthetic_at(4, NOV + 300_000);
        brought.extend(synthetic_at(6, DEC + 300_000));
        let mut writer = import(&db, db.store(), run_2).await;
        let block = import_block(&brought, RelayId(1));
        Box::pin(writer.block(block, counted)).await.unwrap();
        writer.finish().await.unwrap();
        prune::apply_with(db.store(), Action::Import(run_2), Hooks::killed(3))
            .await
            .unwrap();
        if back > 0 {
            commit(&db, 2, &brought[3..3 + back], NEXT_DAY).await;
            super::clean_stop(&db).await;
        }
        if stops_again {
            let away = async |from: &str, to: &str| {
                let sql = format!("ALTER TABLE {from} RENAME TO {to}");
                db.postgres().batch_execute(&sql).await.unwrap();
            };
            away("part_snapshot", "part_snapshot_away").await;
            prune::finish_running(db.store()).await.unwrap_err();
            away("part_snapshot_away", "part_snapshot").await;
        }
        assert_eq!(prune::finish_running(db.store()).await.unwrap().len(), 1);
        let (stored, events, _) = counts(&db).await;
        found.push((back, stops_again, stored, events));
    }
    let want = [
        (3, false, Some(43), 43),
        (0, true, Some(40), 40),
        (3, true, Some(43), 43),
    ];
    assert_eq!(found, want);
}

// Property (docs/spec/deploy.md#restore, "A damaged backup"): a table with no month, or a PostgreSQL file, that is
// damaged ends the restore with exit 2 and no row of the backup in either engine: the text names the backup, the table
// and the newest older backup that may be good, and that one restores into the same engines at once. The plan refuses
// the same way what a listing shows. The older backup that lacks the same part is not named, and with no older one the
// text says so. Source of truth: the bytes changed here, count() of every table of B, and a restore of the backup named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_registry_stops() {
    let a = seeded().await;
    let target = target(&a).await;
    let (first, second, _) = two_backups(&target, &a).await;
    let hosts = "INSERT INTO hosts (id, name) SELECT 900 + number, concat('h', toString(number)) FROM numbers(500)";
    a.clickhouse().query(hosts).execute().await.unwrap();
    let third = run(a.store(), &target, plan(start() + 120))
        .await
        .unwrap()
        .id;
    let m = manifest(&target, &third).await;
    let host = entry(&m, "hosts", "all").clone();
    let before = manifest(&target, &second).await;
    let before = entry(&before, "hosts", "all");
    assert_ne!(
        before.piece, host.piece,
        "the piece of the third backup is its own"
    );
    assert_eq!(host.chain.last(), Some(&before.piece));

    let b = TempDb::unmigrated().await;
    let files = |of: &Manifest, table: &str| -> String {
        let f = of.postgres.iter().find(|f| f.table == table).unwrap();
        of.path_of(f)
    };
    let byte = data_file(&target, &host.piece).await;
    for (path, cut, names) in [
        (byte, false, "hosts"),
        (files(&m, "relay"), false, "the PostgreSQL table relay"),
        (files(&m, "job"), true, "the PostgreSQL table job"),
    ] {
        let good = target.get(&path).await.unwrap().unwrap();
        let mut bad = good.clone();
        if cut {
            bad.truncate(good.len() - 1);
        } else {
            bad[good.len() / 2] ^= 0x20;
        }
        target.put(&path, bad).await.unwrap();
        let told = |e: &Error| {
            let Error::RestoreRefused { reason, fix } = e else {
                panic!("{path}: {e}");
            };
            assert!(
                reason.starts_with(&format!("backup {third} is damaged: {names}, ")),
                "{reason}"
            );
            assert!(
                fix.ends_with(&format!("bigbrotr restore {second} --confirm={second}")),
                "{fix}"
            );
            assert_eq!(e.exit_code(), 2);
        };
        let shown = restore::plan(b.store(), &target, &third, None).await;
        match cut {
            true => told(&shown.unwrap_err()),
            false => assert!(shown.unwrap().ok),
        }
        told(&onto(&b, &target, &third).await.unwrap_err());
        let left: Vec<String> = b
            .clickhouse()
            .query(
                "SELECT name FROM system.tables WHERE database = currentDatabase() AND total_rows > 0 \
                 AND name NOT IN ('schema_migrations', 'schema_views', 'kinds')",
            )
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(left, Vec::<String>::new(), "{path}");
        for table in ["relay", "job", "batch", "backup_proof", "cursor"] {
            let sql = format!("SELECT count(*) FROM {table}");
            let n: i64 = b.postgres().query_one(&sql, &[]).await.unwrap().get(0);
            assert_eq!(n, 0, "{path}: {table}");
        }
        let marked: bool = b
            .postgres()
            .query_one("SELECT to_regclass('restore_mark') IS NOT NULL", &[])
            .await
            .unwrap()
            .get(0);
        assert!(!marked, "{path}");
        target.put(&path, good).await.unwrap();
    }

    // The second backup lacks its own registry file too: the first one is named; and that one is not there: none is.
    let relay_2 = files(&manifest(&target, &second).await, "relay");
    let relay_1 = files(&manifest(&target, &first).await, "relay");
    target.delete(&files(&m, "relay")).await.unwrap();
    target.delete(&relay_2).await.unwrap();
    let e = restore::plan(b.store(), &target, &third, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&e, Error::RestoreRefused { fix, .. } if fix.contains(&format!("restore {first} "))),
        "{e:?}"
    );
    let back = target.get(&relay_1).await.unwrap().unwrap();
    target.delete(&relay_1).await.unwrap();
    let e = restore::plan(b.store(), &target, &third, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&e, Error::RestoreRefused { fix, .. } if fix.starts_with("no older backup")),
        "{e:?}"
    );
    target.put(&relay_1, back).await.unwrap();

    let doc = onto(&b, &target, &first).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    assert_eq!(rows(&b, "events", "202412").await, 20);
    clean(&target).await;
}

// Property (docs/spec/deploy.md#damaged-backup): what a prune took out between two backups stays out of the record when
// the older piece stands in for a month of the newer one that is damaged: the body does not come back with an older piece
// of `events`, no sighting or transition of it comes back with an older piece of its table, and no invariant of `doctor`
// is broken. Source of truth: the event that `prune --id` removed here, and the rows of B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pruned_event_stays_out() {
    let a = two_months().await;
    a.make_views().await;
    let target = target(&a).await;
    let old = synthetic_at(20, NOV + 1_000);
    let gone = &old[1];
    // The month keeps a transition after the prune, so both backups have a piece of it.
    let relays = super::relays(&a, 2).await;
    audited(&a, relays[0], &[(&old[2], 1)]).await;
    let at = start();
    run(a.store(), &target, plan(at)).await.unwrap();
    rebuilt(&a, Locator::IdIndex).await;
    super::prune::confirmed(a.store(), Action::Id(gone.id)).await;
    let more = synthetic_at(10, NOV + 500_000);
    commit(&a, 2, &more, NEXT_DAY).await;
    super::clean_stop(&a).await;
    // Another count of rows: the backups of this test are an hour ahead of the parts, so the count alone shows a change.
    audited(&a, relays[0], &[(&more[0], 2)]).await;
    let second = run(a.store(), &target, plan(at + 60)).await.unwrap().id;
    let m = manifest(&target, &second).await;
    let every_day = || doctor::Args {
        full: true,
        ..doctor::Args::waiting(Duration::ZERO)
    };
    let source = doctor::run_with(a.store(), every_day()).await.unwrap();
    assert!(source.ok, "{source:?}");

    for table in ["events", "sightings", "transitions"] {
        let path = data_file(&target, &entry(&m, table, "202411").piece).await;
        let bytes = target.get(&path).await.unwrap().unwrap();
        let mut bad = bytes.clone();
        bad[bytes.len() / 2] ^= 0x20;
        target.put(&path, bad).await.unwrap();
        let b = TempDb::unmigrated().await;
        let doc = onto(&b, &target, &second).await.unwrap();
        assert_eq!(doc.damaged.len(), 1, "{doc:?}");
        assert!(doc.damaged[0].instead.is_some(), "{doc:?}");
        for of in ["events", "sightings", "transitions"] {
            let sql = format!("SELECT count() FROM {of} WHERE id = unhex(?)");
            let id = hex::encode(gone.id.0);
            let n: u64 = b
                .clickhouse()
                .query(&sql)
                .bind(id)
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(
                n, 0,
                "{table} damaged: a row of {of} names the pruned event"
            );
        }
        let healthy = doctor::run_with(b.store(), every_day()).await.unwrap();
        assert!(healthy.ok, "{table}: {healthy:?}");
        target.put(&path, bytes).await.unwrap();
    }
    clean(&target).await;
}
