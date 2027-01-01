//! `restore` from the service s3 of compose.yaml into a second database pair (docs/spec/deploy.md#restore). The pair
//! of the backup is A, the empty pair is B. The truths: the rows written into A here, the manifests at the target,
//! `count()` on B with SQL written here, and `doctor` of B.

use std::future::pending;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::{Event, EventId, Kind};
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::{keys, signed, synthetic_at};

use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback::Key;
use bigbrotr_store::disk::{DiskFreeMin, apply_engine_setting};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::lookup::{self, LookupError, Plan as ReadPath};
use bigbrotr_store::migrations::{self, BackupResult, CLICKHOUSE, Files, Migration, Options};
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::{Point, run, run_with};
use bigbrotr_store::ops::restore::{self, Restore, RestoreDoc, SAMPLE};
use bigbrotr_store::ops::{Hooks, LOCATORS, OpsReport, Plan, doctor, rebuild, reconcile};
use bigbrotr_store::pg::rows::epoch_journal::{self, Entry, Journal, PART};
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Lane;
use bigbrotr_store::{Error, Store, StoreCmd};
use clap::Parser;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::backup::{DEC, NOV, OwnCollection, SECRET, clean, manifest, plan, start, target};
use super::compact::ROOM;
use super::governor::with_go_ahead;
use super::prune::canon_loader;
use super::rebuild::{commit, ok, states};
use super::{COPY, W_MS, clean_stop, copy, random_rows, record};

/// The record tables that `record` does not fill, given 3 rows each by `generateRandom` with a fixed seed: no check
/// of the record reads them, and a restore must bring them back like the others.
const RANDOM: [&str; 7] = [
    "checks",
    "rounds",
    "relay_state_log",
    "relay_of_url",
    "hosts",
    "prune_kept",
    "prune_stats",
];

/// A folder of the test under the target folder of cargo, removed when the test ends.
pub(crate) struct Folder(PathBuf);

impl Folder {
    pub(crate) fn new(name: &str) -> Folder {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A, with a record of 20 signed events in each of 2024-11 and 2024-12, a `config_log` row with provenance `all`, a
/// `prune_log` row `done`, an import with id 3, a run of the ranking and 3 random rows in each table
/// of `RANDOM`: every record table holds rows.
pub(crate) async fn seeded() -> TempDb {
    let a = TempDb::new().await;
    let mut events = synthetic_at(20, NOV + 1_000);
    events.extend(synthetic_at(20, DEC + 1_000));
    record(&a, &events).await;
    let ch = a.clickhouse();
    for sql in [
        "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (now64(3) - 86400 * 400, '', 'all', '{}')",
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) \
         VALUES (1, now64(3), 'months', '[]', [], 'done', 3, 0, now64(3))",
        "INSERT INTO imports (id, source, format) VALUES (3, 'jsonl:early', 'jsonl')",
    ] {
        ch.query(sql).execute().await.unwrap();
    }
    for table in RANDOM {
        random_rows(&a, table).await;
    }
    super::backup::ranking_run(&a, 1, true).await;
    a
}

/// Gives the parts of `db` the number of a tenth change, more than any table of a restore here has blocks: the deletes of
/// `prune` and the change of `readings` by an earlier restore write such parts.
pub(crate) async fn mutated(db: &TempDb) {
    for table in ["events", "copy_changes", "readings"] {
        for _ in 0..9 {
            let none = format!("DELETE FROM {table} WHERE 0");
            db.clickhouse().query(&none).execute().await.unwrap();
        }
    }
}

/// The rows of `table` on `db`; 0 while it is not there yet.
async fn rows_of(db: &TempDb, table: &str) -> u64 {
    let sql = "SELECT toUInt64(coalesce(sum(total_rows), 0)) FROM system.tables \
               WHERE database = currentDatabase() AND name = ?";
    let rows = db.clickhouse().query(sql).bind(table).fetch_one();
    rows.await.unwrap()
}

/// `count()` of each partition of each table that `m` names, on `db`.
async fn counts(db: &TempDb, m: &Manifest) -> Vec<(String, String, u64)> {
    let mut out = Vec::new();
    for e in &m.tables {
        let n: u64 = db
            .clickhouse()
            .query(&format!(
                "SELECT count() FROM `{}` WHERE _partition_id = ?",
                e.table
            ))
            .bind(&e.partition)
            .fetch_one()
            .await
            .unwrap();
        out.push((e.table.clone(), e.partition.clone(), n));
    }
    out
}

fn want(m: &Manifest) -> Vec<(String, String, u64)> {
    m.tables
        .iter()
        .map(|e| (e.table.clone(), e.partition.clone(), e.rows))
        .collect()
}

fn plan_of<'a>(id: &'a str, config_out: &'a Path) -> Restore<'a> {
    Restore {
        id,
        from: None,
        confirm: Some(id),
        config_out,
        lock_wait: Duration::from_secs(5),
        s3_tries: 12,
        sample: SAMPLE,
    }
}

/// Restores into `b`. The relay map is loaded then, with the rows of the backup and before any read of it: the migrations of
/// the restore make the dictionary while its table has no row.
async fn restore_into(b: &TempDb, target: &Target, r: &Restore<'_>) -> RestoreDoc {
    let doc = restore::run(b.store(), target, r).await.unwrap();
    let one = async |sql: &str| -> String {
        let row = b.clickhouse().query(sql).fetch_one();
        row.await.unwrap()
    };
    let state = "SELECT toString(status) FROM system.dictionaries \
                 WHERE database = currentDatabase() AND name = 'relay_of_url_now'";
    assert_eq!(one(state).await, "LOADED");
    let loaded =
        "SELECT toString(arraySort(groupArray((relay_url_id, relay_id)))) FROM relay_of_url_now";
    let written = "SELECT toString(arraySort(groupArray((r, c)))) FROM \
                   (SELECT toUInt64(relay_url_id) AS r, argMax(relay_id, version) AS c FROM relay_of_url GROUP BY r)";
    assert_eq!(one(loaded).await, one(written).await);
    doc
}

/// A store of the pair of `b` whose PostgreSQL user is `user`.
async fn as_postgres_user(b: &TempDb, user: &str, password: &str) -> Store {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    // The URL of the tests with this login in place of its user: `scheme://user:password@rest`.
    let pg = b.postgres_url();
    let (scheme, rest) = pg.split_once("://").unwrap();
    Store::connect(
        &format!("{}/{}", ch.trim_end_matches('/'), b.name()),
        &format!(
            "{scheme}://{user}:{password}@{}",
            rest.split_once('@').unwrap().1
        ),
    )
    .await
    .unwrap()
}

/// The restore of the backup `id` at `target` into the pair of `b`, as `on_a_new_host` runs it.
pub(crate) async fn onto(b: &TempDb, target: &Target, id: &str) -> Result<RestoreDoc, Error> {
    through(b, b.store(), target, id).await
}

/// `onto` with the connections of `store`, a store of `b`.
pub(crate) async fn through(
    b: &TempDb,
    store: &Store,
    target: &Target,
    id: &str,
) -> Result<RestoreDoc, Error> {
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    restore::run(store, target, &plan_of(id, &toml)).await
}

/// The rows of every table of the PostgreSQL schema of `db`, by name.
async fn pg_rows(db: &TempDb) -> Vec<(String, i64)> {
    let pg = db.postgres();
    let tables: Vec<String> = pg
        .query(
            "SELECT tablename::text FROM pg_tables WHERE schemaname = current_schema() ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let mut out = Vec::new();
    for t in tables {
        let n: i64 = pg
            .query_one(&format!("SELECT count(*) FROM \"{t}\""), &[])
            .await
            .unwrap()
            .get(0);
        out.push((t, n));
    }
    out
}

// Property (test `backup_verify_restores_counts`, docs/spec/deploy.md#restore): a backup of A with rows in every record
// table, whose settings are no more those of the schema files because maintain wrote `disk_free_min` into them,
// restored into an empty B: each partition of each table holds
// the rows of the manifest, each PostgreSQL table the rows of its file, `job` beside them the mark of the restore and
// the time that the next NIP-85 signing comes after (docs/spec/nip85.md#signing), `doctor` of B exits 0 with every
// invariant 0 and no snapshot of the parts of A, whose block numbers are not those of B, `migrate` needs no backup
// before the next migration. Source of truth: the rows written into A, the manifest and count() on B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_verify_restores_counts() {
    let a = seeded().await;
    let set = apply_engine_setting(a.store(), DiskFreeMin::Bytes(1)).await;
    assert!(set.unwrap().contains(&"readings".to_owned()));
    let check = "INSERT INTO checks (type, relay_url_id, at, written_by, status) VALUES ('read', 5, now64(3), 1, 'ok')";
    a.clickhouse().query(check).execute().await.unwrap();
    let target = target(&a).await;
    let parts = bigbrotr_store::ops::compact::snapshot(a.store()).await;
    assert!(parts.unwrap() > 0);
    // The daily backup ran on the old host: the one of the new host is due at once.
    let daily = "INSERT INTO job (name, state) VALUES ('maintain:backup', 'running')";
    a.postgres().execute(daily, &[]).await.unwrap();
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    let named: Vec<&str> = m.tables.iter().map(|e| e.table.as_str()).collect();
    for table in [
        "events",
        "copy_changes",
        "readings",
        "relay_urls",
        "hosts",
        "checks",
        "rounds",
        "relay_state_log",
        "relay_of_url",
        "config_log",
        "prune_kept",
        "prune_log",
        "prune_stats",
        "imports",
        "schema_migrations",
    ] {
        assert!(
            named.contains(&table),
            "the manifest names no partition of {table}"
        );
    }
    assert!(m.tables.iter().all(|e| e.rows > 0), "{m:?}");

    let mut b = TempDb::unmigrated().await;
    b.sync_with(|| Ok(()));
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &toml);
    let doc = restore_into(&b, &target, &r).await;
    assert!(doc.ok, "{doc:?}");
    assert_eq!(counts(&b, &m).await, want(&m));
    // The restore merged the tables of which a start writes each row in doubt again (docs/spec/flow.md#doubt).
    for table in ["readings", "copy_changes", "docs", "certs", "ip_info"] {
        assert_eq!(b.in_doubt(table).await, [""; 0], "{table}");
    }
    // No piece holds the table that a view writes: it is computed from the rows that came back.
    let checked = async |db: &TempDb| -> Vec<String> {
        let sql = "SELECT toString((day, relay_url_id, groupUniqArrayArray(runs))) FROM check_day WHERE relay_url_id = 5 \
                   GROUP BY day, relay_url_id";
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    };
    let there = checked(&a).await;
    assert!(there.len() == 1 && !named.contains(&"check_day"));
    assert_eq!(checked(&b).await, there);
    let pg = pg_rows(&b).await;
    for f in &m.postgres {
        let n = pg
            .iter()
            .find(|(t, _)| *t == f.table)
            .map(|(_, n)| *n)
            .unwrap();
        // restore's reconcile copies relays and hosts; restore writes the state of each locator.
        if ["relay_url", "host"].contains(&f.table.as_str()) {
            assert!(
                u64::try_from(n).unwrap() >= f.rows,
                "{}: {n} of {}",
                f.table,
                f.rows
            );
        } else if f.table == "job" {
            let sql = "SELECT concat_ws(' ', name, state, args ->> 'id') FROM job ORDER BY name";
            let jobs = b.postgres().query(sql, &[]).await.unwrap();
            let jobs: Vec<String> = jobs.iter().map(|r| r.get(0)).collect();
            let id = &backup.id;
            let want = [
                format!("backup running {id}"),
                "nip85 done".to_owned(),
                format!("restore done {id}"),
            ];
            assert_eq!(
                (jobs, f.rows),
                (want.to_vec(), 2),
                "the row of the backup and two marks, and no daily backup"
            );
        } else if f.table == "derived" {
            assert_eq!((n, f.rows), (5, 0), "one row per locator");
        } else {
            assert_eq!(u64::try_from(n).unwrap(), f.rows, "{}", f.table);
        }
    }
    assert_eq!(doc.orphans_removed, 0);
    assert_eq!(doc.scrub.checked, 40);
    assert_eq!(std::fs::read(&toml).unwrap(), b"[collect]\n");
    let every_day = doctor::Args {
        full: true,
        ..doctor::Args::waiting(Duration::ZERO)
    };
    let healthy = doctor::run_with(b.store(), every_day).await.unwrap();
    assert_eq!(healthy.parts, None);
    let report = OpsReport::Doctor(Box::new(healthy));
    assert_eq!(report.exit_code(), 0, "{report:?}");

    // `migrate` takes this backup for the one before the next migration, and does not read the target.
    let next = Migration {
        version: CLICKHOUSE.last().unwrap().version + 1,
        name: "next",
        sql: "-- online\nSELECT 1",
    };
    let clickhouse: Vec<Migration> = CLICKHOUSE.iter().copied().chain([next]).collect();
    let unread = || panic!("the target is not read");
    let planned = migrations::run(
        b.store(),
        &Options {
            files: Files {
                clickhouse: &clickhouse,
                ..Files::BINARY
            },
            dry_run: true,
            backup: Some(&unread),
            ..Options::new()
        },
    )
    .await
    .unwrap();
    assert_eq!(planned.backup.result, BackupResult::Restored);
    assert_eq!(planned.backup.id.as_deref(), Some(backup.id.as_str()));

    let json = serde_json::to_string(&doc).unwrap();
    assert!(
        json.starts_with("{\"format\":\"bigbrotr.restore/1\",\"ok\":true,"),
        "{json}"
    );
    clean(&target).await;
}

// Property: after a restore an alias counts with its canonical relay at the first read, before any change of the map. Source of
// truth: the two addresses, their readings and the row of the map that the test writes into A.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alias_counts_with_its_relay() {
    let a = seeded().await;
    for sql in [
        "INSERT INTO readings (relay_url_id, started_at, looks_at, with_auth, ended_at) \
         SELECT number, now64(3), 'live', false, now64(3) FROM numbers(4000000001, 2)",
        "INSERT INTO relay_of_url (relay_url_id, relay_id, version) VALUES (4000000002, 4000000001, 4294967295)",
    ] {
        a.clickhouse().query(sql).execute().await.unwrap();
    }
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    restore_into(&b, &target, &plan_of(&backup.id, &toml)).await;
    let relays: Vec<(u32, u64)> = b
        .clickhouse()
        .query(
            "SELECT dictGetOrDefault(relay_of_url_now, 'relay_id', toUInt64(relay_url_id), relay_url_id) AS r, count() FROM readings \
             WHERE relay_url_id > 4000000000 GROUP BY r ORDER BY r",
        )
        .fetch_all()
        .await
        .unwrap();
    assert!(relays.contains(&(4_000_000_001, 2)), "{relays:?}");
}

// Property (test `restore::refuses_non_empty`): ClickHouse with a row, or PostgreSQL with a row, is exit 2 and the
// engines are as before; a backup of a newer schema than this binary (the files of this binary and one more) is exit
// 2 and changes nothing. Engines that `migrate` alone has filled count as empty: a restore stopped after its
// migrations runs again and passes, and a heavy migration that `migrate` wrote `done` there has no row after it, so it
// waits for consent as it did in A. Restricted: the SQL user `collect` cannot restore into the empty B: its first DDL
// is refused, nothing of the backup is written into B, and the error is no success. Source of truth: the rows and
// tables of B read before and after, the manifest rewritten here, and the grants of migration 0001.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_non_empty() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::new().await;
    canon_loader(&b).await;
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &toml);
    let mut t = Cases::default();

    t.case("the SQL user collect restores");
    let collect = b.store_as("collect").await;
    let passed = restore::run(&collect, &target, &r).await.is_ok();
    t.ok(!passed, "the restore passed");
    let rows: u64 = b
        .clickhouse()
        .query(
            "SELECT toUInt64(coalesce(sum(total_rows), 0)) FROM system.tables \
             WHERE database = currentDatabase() AND name NOT IN ('schema_migrations', 'schema_views', 'kinds')",
        )
        .fetch_one()
        .await
        .unwrap();
    t.eq(rows, 0);

    t.case("ClickHouse holds a row");
    b.clickhouse()
        .query(&format!("INSERT INTO events (created_at) VALUES ({DEC})"))
        .execute()
        .await
        .unwrap();
    let before = pg_rows(&b).await;
    let e = restore::run(b.store(), &target, &r).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(
        e.to_string().contains("is not empty (1 rows in events)"),
        "{e}"
    );
    assert_eq!(pg_rows(&b).await, before);
    assert!(!toml.exists());
    b.clickhouse()
        .query("TRUNCATE TABLE events")
        .execute()
        .await
        .unwrap();

    t.case("PostgreSQL holds a row");
    b.postgres()
        .execute(
            "INSERT INTO host (name, network) VALUES ('x.example.com', 'clearnet')",
            &[],
        )
        .await
        .unwrap();
    let e = restore::run(b.store(), &target, &r).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(
        e.to_string().contains("postgres table host is not empty"),
        "{e}"
    );
    b.postgres().execute("DELETE FROM host", &[]).await.unwrap();

    t.case("a backup of a newer schema");
    let mut newer = manifest(&target, &backup.id).await;
    let kept = newer.clone();
    // A newer build of the same files: one file more, after the files of this binary.
    newer.schema.clickhouse += 1;
    newer.schema_files.clickhouse.push("f".repeat(64));
    let path = format!("backups/{}/BACKUP.json", backup.id);
    target
        .put(&path, serde_json::to_vec(&newer).unwrap())
        .await
        .unwrap();
    let e = restore::run(b.store(), &target, &r).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(e.to_string().contains("this binary knows"), "{e}");
    target
        .put(&path, serde_json::to_vec(&kept).unwrap())
        .await
        .unwrap();

    t.case("PostgreSQL holds a rewrite that was asked for");
    let heavy = "INSERT INTO job (name, state) VALUES ('migrate:clickhouse/0099_heavy_probe', $1)";
    b.postgres().execute(heavy, &[&"queued"]).await.unwrap();
    let e = restore::run(b.store(), &target, &r).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    b.postgres().execute("DELETE FROM job", &[]).await.unwrap();

    // B holds the tables of every migration and the rows that migrate itself writes, those of a write of `kinds` that
    // stopped among them, as after a restore killed after its migrations: it runs again and passes. The `done` row of a
    // heavy migration, which migrate writes on empty tables, goes with it: the record of A, which the restore brings,
    // is not in the new form.
    t.case("the engines hold what migrate wrote");
    b.postgres().execute(heavy, &[&"done"]).await.unwrap();
    // So does the row of a `backup run` that was refused on those engines, which `status backup` shows: it wrote
    // nothing. A failed run is a sign of a record.
    let refused = Target::parse("file:///mnt/usb/bigbrotr-backups", || unreachable!()).unwrap();
    let e = run(b.store(), &refused, plan(start())).await.unwrap_err();
    assert!(e.to_string().starts_with("this is not a backup"), "{e}");
    let of_backup = "SELECT count(*) FROM job WHERE name = 'backup' AND state = 'refused'";
    let rows: i64 = b.postgres().query_one(of_backup, &[]).await.unwrap().get(0);
    t.eq(rows, 1);
    let named = "INSERT INTO job (name, args, state) VALUES ('backup', '{\"by\": \"backup run\", \"id\": \"x\"}', 'failed')";
    b.postgres().execute(named, &[]).await.unwrap();
    let e = restore::plan(b.store(), &target, &backup.id, None)
        .await
        .unwrap_err();
    assert!(
        e.to_string().contains("postgres table job is not empty"),
        "{e}"
    );
    let sql = "DELETE FROM job WHERE args ->> 'id' = 'x'";
    b.postgres().execute(sql, &[]).await.unwrap();
    let planned = restore::plan(b.store(), &target, &backup.id, None)
        .await
        .unwrap();
    t.eq(planned.id.clone(), backup.id.clone());
    for sql in [
        "CREATE TABLE kinds_next AS kinds",
        "INSERT INTO kinds_next SELECT * FROM kinds",
    ] {
        b.clickhouse().query(sql).execute().await.unwrap();
    }
    let doc = restore::run(b.store(), &target, &r).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    assert_eq!(counts(&b, &kept).await, want(&kept));
    let sql = "SELECT count(*) FROM job WHERE starts_with(name, 'migrate:')";
    let rewrites: i64 = b.postgres().query_one(sql, &[]).await.unwrap().get(0);
    t.eq(rewrites, 0);
    let rows: i64 = b.postgres().query_one(of_backup, &[]).await.unwrap().get(0);
    t.eq(rows, 0);
    // Now B holds rows of a restore that ended.
    t.case("a second restore");
    let e = restore::run(b.store(), &target, &r).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(e.to_string().contains("is not empty"), "{e}");
    clean(&target).await;
}

// Property (docs/spec/data.md#write-chain "After a restore"): an event in the backup with no copy, as one written
// after `copy_changes` was copied and before `events`: restore removes it and counts it
// in `orphans_removed`. It looks for them in parts that fit half the memory of ClickHouse, at most 8 GB, as `doctor` does, so
// a large day does not stop a restore at its end. The events that have no copy by design
// stay, and `doctor` counts 0 `events_without_copy` and exits 0: one on a later insert day
// whose provenance was `off`, and on the day of the first one an event that `prune_kept` names and one of a month whose
// copies `prune --provenance` removed. Source of truth: the four events planted here in the pause of the backup, the
// `off` row planted with them, the rows of the two prunes, and the cut (`epoch.insert_day` of the manifest).
//
// Property: the PostgreSQL files are older than the ClickHouse pieces: a relay and an import written into
// ClickHouse after the PostgreSQL copy are in the backup with ids that its sequences never gave. After the restore the
// next relay id and the next import id are above every id in ClickHouse, the next row of
// each table whose ids come from a sequence (an alias test that waits, a host, a relay, a job) takes an id above those
// loaded, and `doctor` counts no sequence behind the data. A copy of a later import with no `imports`
// row (the import was cut) makes `doctor` count the sequence, and `reconcile` moves it above that number once. Source of
// truth: the ids planted here in the pause of the backup, the catalog of B for the tables with a sequence, and the ids
// that B then gives. Restricted: the PostgreSQL user that restores owns the database and is no superuser.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_written_during_the_backup() {
    let a = seeded().await;
    let target = target(&a).await;
    let cut: i32 = a
        .postgres()
        .query_one("SELECT max(insert_day) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    let [orphan, later, kept, pruned] = [DEC + 50_000, DEC + 60_000, DEC + 70_000, NOV + 50_000]
        .map(|at| synthetic_at(1, at).remove(0));
    let off_from_ms = (i64::from(cut) + 1) * 86_400_000;
    for sql in [
        format!(
            "INSERT INTO prune_kept SELECT 202412, {cut}, {}, unhex('{}')",
            kept.created_at,
            hex::encode(kept.id.0)
        ),
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) \
         VALUES (2, now64(3), 'provenance', '[202411]', [], 'done', 3, 0, now64(3))"
            .to_owned(),
    ] {
        a.clickhouse().query(&sql).execute().await.unwrap();
    }
    let waits = "INSERT INTO alias_journal (test) VALUES ('{}') RETURNING id";
    for id in [1i64, 2] {
        let given: i64 = a.postgres().query_one(waits, &[]).await.unwrap().get(0);
        assert_eq!(given, id);
    }
    let plant = async {
        a.postgres().query_one(waits, &[]).await.unwrap();
        for (e, insert_day) in [
            (&orphan, cut),
            (&later, cut + 1),
            (&kept, cut),
            (&pruned, cut),
        ] {
            a.clickhouse()
                .query(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
                     VALUES (?, unhex(?), ?, unhex(?), unhex(?), ?, ?, ?, 'full', ?)",
                )
                .bind(e.kind.0)
                .bind(hex::encode(e.pubkey.0))
                .bind(e.created_at)
                .bind(hex::encode(e.id.0))
                .bind(hex::encode(e.sig))
                .bind(e.tags.clone())
                .bind(e.content.clone())
                .bind(u32::try_from(e.content.len()).unwrap())
                .bind(insert_day)
                .execute()
                .await
                .unwrap();
        }
        a.clickhouse()
            .query("INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (fromUnixTimestamp64Milli(?), '', 'off', '{}')")
            .bind(off_from_ms)
            .execute()
            .await
            .unwrap();
        for sql in [
            "INSERT INTO relay_urls (id, url, network, host, norm_version, secret_path) \
             VALUES (5000, 'wss://late.example.com', 'clearnet', 0, 1, 0)",
            // The backup lists the partitions when it starts: the partition of `imports` is there by the import 3.
            "INSERT INTO imports (id, source, format) VALUES (41, 'jsonl:late', 'jsonl')",
        ] {
            a.clickhouse().query(sql).execute().await.unwrap();
        }
    };
    let backup = run_with(
        a.store(),
        &target,
        plan(start()),
        Hooks::awaiting(Point::Listed("readings"), plant),
    )
    .await
    .unwrap();
    let m = manifest(&target, &backup.id).await;
    assert_eq!(m.epoch.insert_day, Some(cut));
    let b = TempDb::unmigrated().await;
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &toml);
    let owner = format!("{}_own", b.name());
    let pg = b.postgres();
    pg.batch_execute(&format!(
        "CREATE ROLE {owner} LOGIN NOSUPERUSER PASSWORD 'own'; ALTER DATABASE {} OWNER TO {owner}",
        b.name()
    ))
    .await
    .unwrap();
    let doc = restore::run(&as_postgres_user(&b, &owner, "own").await, &target, &r).await;
    pg.batch_execute(&format!(
        "REASSIGN OWNED BY {owner} TO CURRENT_USER; DROP ROLE {owner}"
    ))
    .await
    .unwrap();
    assert!(doc.as_ref().is_ok_and(|d| d.ok), "{doc:?}");
    let doc = doc.unwrap();
    let mut t = Cases::default();

    t.case("an event without copy");
    t.eq(doc.orphans_removed, 1);
    let planted = [&orphan, &later, &kept, &pruned].map(|e| hex::encode(e.id.0));
    let left: Vec<String> = b
        .clickhouse()
        .query("SELECT lower(hex(id)) FROM events WHERE has(?, lower(hex(id))) ORDER BY indexOf(?, lower(hex(id)))")
        .bind(&planted[..])
        .bind(&planted[..])
        .fetch_all()
        .await
        .unwrap();
    t.eq(&left[..], &planted[1..]);

    // The three events that stay are no fault, and the restore left no other, so `doctor` exits 0 on this record
    // (docs/spec/deploy.md#restore, step 9).
    // Every day: no day job has stored a check of the closed ones.
    let doctor = async || {
        let args = doctor::Args {
            full: true,
            ..doctor::Args::waiting(Duration::ZERO)
        };
        doctor::run_with(b.store(), args).await.unwrap()
    };
    let after = doctor().await;
    let report = OpsReport::Doctor(Box::new(after.clone()));
    t.ok(report.exit_code() == 0, format!("{:?}", after.findings));
    t.eq(after.invariants.unwrap().events_without_copy, 0);
    b.known_by_the_rule().await;

    t.case("a relay and an import above the sequences");
    let relay: i64 = pg
        .query_one(
            "SELECT nextval(pg_get_serial_sequence('relay_url', 'id'))",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(relay > 5000, "next relay id {relay}");

    // The writers that start after the restore: the next row of each table whose ids come from a sequence.
    let next = [
        ("alias_journal", waits),
        (
            "host",
            "INSERT INTO host (name, network) VALUES ('next.example.com', 'clearnet') RETURNING id::bigint",
        ),
        (
            "job",
            "INSERT INTO job (name, state) VALUES ('next', 'queued') RETURNING id",
        ),
        (
            "relay_url",
            "INSERT INTO relay_url (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ('wss://next.example.com', 1, 'clearnet', 'active', now(), now(), 'seed') RETURNING id::bigint",
        ),
    ];
    let with_sequence: Vec<String> = pg
        .query(
            "SELECT table_name::text FROM information_schema.columns WHERE table_schema = current_schema() \
               AND (is_identity = 'YES' OR column_default LIKE 'nextval(%') ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        with_sequence,
        next.map(|(table, _)| table),
        "a table with no next row here"
    );
    for (table, insert) in next {
        let loaded: i64 = pg
            .query_one(&format!("SELECT max(id)::bigint FROM {table}"), &[])
            .await
            .unwrap()
            .get(0);
        let id: i64 = pg.query_one(insert, &[]).await.unwrap().get(0);
        assert!(id > loaded, "{table}: next id {id}, loaded up to {loaded}");
    }
    let import = async || -> i64 {
        pg.query_one("SELECT nextval('import_id')", &[])
            .await
            .unwrap()
            .get(0)
    };
    assert_eq!(import().await, 42);
    let behind = async || {
        let inv = doctor().await.invariants.unwrap();
        inv.identity_sequences_behind_data
    };
    assert_eq!(behind().await, 0);

    // After the check that `doctor` exits 0: this copy has no event.
    t.case("a copy of an import that was cut");
    b.clickhouse()
        .query("INSERT INTO copy_changes (id, relay_url_id, method, import_id) VALUES (repeat('a', 32), 5000, 'import', 60)")
        .execute()
        .await
        .unwrap();
    t.eq(behind().await, 1);
    let moved = reconcile::sequences(b.store()).await.unwrap();
    let moved: Vec<(&str, i64, i64)> = moved
        .iter()
        .map(|m| (m.name.as_str(), m.from, m.to))
        .collect();
    t.eq(moved, [("import", 43, 61)]);
    t.eq(import().await, 61);
    t.eq(behind().await, 0);
    t.ok(
        reconcile::sequences(b.store()).await.unwrap().is_empty(),
        "a second reconcile moved a sequence",
    );
    clean(&target).await;
}

// Property: what a restore removes at its end takes no more memory than one job may, however many events one insert day has
// in one second, as those of an import that had not ended. Of 600,000 those with no copy go, and with them one of
// another month; those with one stay, whatever the day of that copy is. One read for the whole day needs 170 MB, and
// a job has 100 MB here. Source of truth: the rows written here, and the memory that ClickHouse counts for each
// statement and for each part that it writes again.
#[tokio::test]
async fn a_large_day_after_the_cut() {
    const EVENTS: u64 = 600_000;
    const LIMIT: u64 = 100_000_000;
    let a = seeded().await;
    let cut: i32 = a
        .postgres()
        .query_one("SELECT max(insert_day) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    let before = rows_of(&a, "events").await;
    for sql in [
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, level, insert_day) \
             SELECT 1, SHA256('author'), if(number = 7, {NOV}, {DEC}), SHA256(toString(number)), 'lean', {cut} \
             FROM numbers({EVENTS})"
        ),
        format!(
            "INSERT INTO copy_changes {COPY} \
             SELECT {DEC}, SHA256(toString(number)), 1, 'live', ({cut} - 1 + number % 3, now64(3), ''), 1 \
             FROM numbers({EVENTS}) WHERE number % 100000 != 7"
        ),
    ] {
        a.clickhouse().query(&sql).execute().await.unwrap();
    }
    let target = target(&a).await;
    let id = run(a.store(), &target, plan(start())).await.unwrap().id;
    let b = TempDb::unmigrated().await;
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    let limit = format!("max_threads = 2, max_untracked_memory = 0, max_memory_usage = {LIMIT}");
    let store = b.store_limited(&limit).await;
    let doc = restore::run(&store, &target, &plan_of(&id, &toml))
        .await
        .unwrap();
    assert_eq!(doc.orphans_removed, 6);
    let left = b
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one::<u64>()
        .await;
    assert_eq!(left.unwrap(), before + EVENTS - 6);
    let memory = b
        .query_log::<(String, u64)>(
            "WITH ? AS db SELECT 'statement', memory_usage FROM system.query_log \
             WHERE current_database = db AND type = 'QueryFinish' AND startsWith(query, 'DELETE FROM events') \
             UNION ALL \
             SELECT 'part', peak_memory_usage FROM system.part_log WHERE database = db AND event_type = 'MutatePart'",
            2,
        )
        .await;
    let of = |what: &str| memory.iter().filter(|(of, _)| of == what).count();
    assert!(of("statement") > 1 && of("part") > 1, "{memory:?}");
    assert!(memory.iter().all(|(_, bytes)| *bytes < LIMIT), "{memory:?}");
    clean(&target).await;
}

/// The database commands as the binary parses them: `StoreCmd` is flattened into its tree.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: StoreCmd,
}

/// The insert day of the cut of the backups of `old_and_new`: 2026-12-10.
const CUT: i32 = 20_797;

/// A record of one profile (kind 0) that arrived 30 days before the cut and one that arrived on its day, under
/// provenance `all`.
async fn old_and_new() -> (TempDb, Event, Event) {
    let a = TempDb::new().await;
    a.clickhouse()
        .query("INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (toDateTime64('2026-01-01', 3, 'UTC'), '', 'all', '{}')")
        .execute()
        .await
        .unwrap();
    let keys = keys();
    let profile = |i: usize, at| signed(&keys[i], at, Kind(0), Vec::new(), "{}".to_owned());
    let (old, new) = (profile(0, NOV), profile(1, DEC));
    commit(&a, 1, std::slice::from_ref(&old), CUT - 30).await;
    commit(&a, 2, std::slice::from_ref(&new), CUT).await;
    clean_stop(&a).await;
    (a, old, new)
}

// Property: at midnight the live lane acknowledges an epoch of the new day while the lane of history has one sealed on
// the old day, whose number it has not taken: its body can land while the backup runs, and no journal row names it. The
// cut of the backup is the day of the lane that is behind, so the restore removes that body, as no copy of it came.
// After a clean stop no such epoch exists, and the cut is the newest day. Source of truth: the body planted here with
// its insert day, the `batch` rows by hand, docs/spec/data.md#write-chain ("After a restore").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cut_is_the_day_of_the_lane_behind() {
    let a = TempDb::new().await;
    a.clickhouse()
        .query("INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (toDateTime64('2026-01-01', 3, 'UTC'), '', 'all', '{}')")
        .execute()
        .await
        .unwrap();
    commit(&a, 1, &synthetic_at(1, NOV), CUT - 1).await;
    commit(&a, 3, &synthetic_at(1, DEC), CUT).await;
    // The mark as the first take of the collect lock leaves it: `migrate` sets it where collect never ran.
    a.postgres()
        .batch_execute(
            "INSERT INTO batch SELECT 2, 'bulk', w, insert_day, 0, 1 FROM batch WHERE epoch = 1; \
             UPDATE collect_stop SET clean = false",
        )
        .await
        .unwrap();
    a.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             VALUES (1, unhex(repeat('01', 32)), ?, unhex(repeat('cd', 32)), unhex(repeat('00', 64)), [], '', 0, 'full', ?)",
        )
        .bind(DEC + 50_000)
        .bind(CUT - 1)
        .execute()
        .await
        .unwrap();
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    assert_eq!(
        (m.epoch.last_acked, m.epoch.insert_day),
        (Some(3), Some(CUT - 1))
    );
    let b = TempDb::unmigrated().await;
    assert_eq!(
        onto(&b, &target, &backup.id).await.unwrap().orphans_removed,
        1
    );
    let bodies: u64 = b
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(bodies, 2);

    clean_stop(&a).await;
    let backup = run(a.store(), &target, plan(start() + 60)).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    assert_eq!(
        (m.epoch.last_acked, m.epoch.insert_day),
        (Some(3), Some(CUT))
    );
    clean(&target).await;
}

/// A whole rebuild of `tbl` on `db`, beside a collect that stops cleanly after it.
pub(crate) async fn rebuilt(db: &TempDb, tbl: Locator) {
    let collect = db.store().collect_lock().await.unwrap();
    let mut progress = |_: &rebuild::MonthDone| ();
    let run = rebuild::run(db.store(), tbl, ROOM, &mut progress);
    let done = with_go_ahead(db, &collect, run).await.unwrap();
    assert!(matches!(done, rebuild::Rebuild::Done(_)), "{tbl:?}");
    clean_stop(db).await;
}

/// The answer to `input` on `db`: the path that found it, or `incomplete` or `not found`.
async fn answer(db: &TempDb, input: &Input) -> &'static str {
    match lookup::event(db.store(), input, None, i64::from(CUT) * 86_400_000).await {
        Ok(found) => match found.plan {
            ReadPath::Ids => "by id",
            ReadPath::Address => "by address",
            ReadPath::Scan => "by scan",
        },
        Err(LookupError::IndexIncomplete(_)) => "incomplete",
        Err(LookupError::NotFound) => "not found",
        Err(e) => panic!("{e}"),
    }
}

// Property: after a restore, an event that arrived 30 days before the cut of the backup answers "index incomplete", by
// its id and by its address (its copies are read through `ids`), and so does an id that no event has.
// After a whole rebuild of each locator the old event is found both ways and the unknown id is "not found". The backup
// holds the state `ok` of `ids`, which says nothing of the empty tables of the new host. Source of truth: docs/spec/deploy.md#restore (step 8),
// docs/spec/api.md#res-event (an id not in `ids` while it is incomplete), and the two events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_day_is_never_not_found() {
    let (a, old, new) = old_and_new().await;
    rebuilt(&a, Locator::Ids).await;
    assert_eq!(states(&a, Locator::Ids).await, ok("ok"));
    let by_id = |e: &Event| Input::Event(e.id);
    let by_address = Input::Address(Coordinate {
        kind: old.kind,
        pubkey: old.pubkey,
        d: String::new(),
    });
    let unknown = Input::Event(EventId([0xab; 32]));
    let answers = async |db: &TempDb| {
        [
            answer(db, &by_id(&old)).await,
            answer(db, &by_address).await,
            answer(db, &by_id(&new)).await,
            answer(db, &unknown).await,
        ]
    };
    let whole = ["by id", "by address", "by id", "not found"];
    canon_loader(&a).await;
    assert_eq!(answers(&a).await, whole);

    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    assert_eq!(m.epoch.insert_day, Some(CUT));
    let b = TempDb::unmigrated().await;
    onto(&b, &target, &backup.id).await.unwrap();
    canon_loader(&b).await;
    assert_eq!(answers(&b).await, ["incomplete"; 4]);
    for tbl in LOCATORS {
        rebuilt(&b, tbl).await;
    }
    assert_eq!(answers(&b).await, whole);
    clean(&target).await;
}

// Property: a backup taken while both lanes of collect have an epoch in flight, each with its bodies written and its
// copies not, holds two open numbers and two journal rows. The restore removes those bodies, as it brings no
// copy of them, and the walk by arrival ends below both numbers. maintain releases both, as no collect runs, and
// keeps the journal rows. The next start of collect finds no body of either row, so it writes no copy and no
// `by_arrival` row, and leaves no open number and no journal row: no body without a copy and no copy without
// its body, in either lane. An epoch of three journal rows comes back whole, and an epoch that waited for a sync of the
// first host does not. An open block of an import comes back with the keys of its bodies, so maintain ends it too. Source of truth: the events of the epochs, `batch`, `open_epoch` and the two journals by SQL,
// docs/spec/flow.md#epoch-number (rules 3 and 4) and docs/spec/data.md#write-chain ("After a restore").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_numbers_of_both_lanes() {
    let a = TempDb::new().await;
    let events = synthetic_at(30, DEC + 1_000);
    let relays = record(&a, &events[..10]).await;
    a.revoke_insert("copy_changes").await;
    let mut writers = a.writers().await;
    for (lane, writer, events) in [
        (Lane::Live, &mut writers.live, &events[10..20]),
        (Lane::Bulk, &mut writers.bulk, &events[20..]),
    ] {
        let number = open_epoch::take(a.postgres(), BodyWriter::Collect(lane), W_MS).await;
        let mut epoch = testkit::epoch(number.unwrap());
        for e in events {
            epoch.push(copy(e, relays[0], W_MS), Seen::New);
        }
        testkit::seal(&mut epoch, W_MS + 1_000, W_MS);
        assert!(writer.commit(&epoch).await.is_err());
    }
    let bodies = async |db: &TempDb| -> u64 {
        let of = "SELECT count() FROM events";
        db.clickhouse().query(of).fetch_one().await.unwrap()
    };
    assert_eq!(
        bodies(&a).await,
        30,
        "the bodies of the cut epochs are stored"
    );
    let keys: Vec<Key> = events[10..12].iter().map(Key::of).collect();
    let import = NonZeroU16::new(3).unwrap();
    open_epoch::take_block(
        &mut super::doctor::pg_session(&a).await,
        import,
        W_MS,
        &keys,
    )
    .await
    .unwrap();
    // An epoch of bodies that never arrived, as a third writer would leave it.
    let long = Journal {
        epoch: u64::try_from(W_MS + 30_000).unwrap(),
        insert_day: 20_796,
        entries: (0..u64::try_from(2 * PART + 1).unwrap())
            .map(|created_at| Entry {
                kind: 1,
                pubkey: [7; 32],
                created_at,
                id: Sha256::digest(created_at.to_le_bytes()).into(),
                relay_url_id: relays[0].0,
                method: 1,
                with_auth: false,
                noticed_at: W_MS,
                level: 30,
            })
            .collect(),
    };
    let written = epoch_journal::write(&mut super::doctor::pg_session(&a).await, &long).await;
    let written = written.unwrap().unwrap();
    let unsynced = "INSERT INTO live_journal (epoch, part, parts, insert_day, acked, whole) VALUES (1, 0, 1, 20796, true, '')";
    a.postgres().batch_execute(unsynced).await.unwrap();
    let target = target(&a).await;
    // These rows can be the only ones after a stop of the host, and only collect writes them again.
    let refused = run(a.store(), &target, plan(start())).await.unwrap_err();
    let Error::BackupRefused { fix, .. } = &refused else {
        panic!("{refused}");
    };
    assert_eq!(fix, "docker compose up -d --no-recreate collect");
    // Collect holds its lock before it has written them again, so a backup waits until they have left the journal.
    let collect = a.store().collect_lock().await.unwrap();
    a.postgres().batch_execute("SELECT 1").await.unwrap();
    let session = super::doctor::pg_session(&a).await;
    let asks = "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname = current_database() \
                AND query LIKE 'SELECT min(epoch), coalesce(sum(octet_length(whole))%')";
    let asked = async {
        while !session
            .query_one(asks, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::task::yield_now().await;
        }
    };
    let mut waits = std::pin::pin!(run(a.store(), &target, plan(start())));
    tokio::select! {
        r = &mut waits => panic!("a backup with an epoch in the journal: {r:?}"),
        () = asked => {}
    }
    let written_again = "DELETE FROM live_journal";
    session.batch_execute(written_again).await.unwrap();
    let backup = waits.await.unwrap();
    drop(collect);

    let b = TempDb::unmigrated().await;
    onto(&b, &target, &backup.id).await.unwrap();
    let restored = epoch_journal::each(b.postgres(), |_| ()).await.unwrap();
    assert_eq!(restored.last(), Some(&written));
    let count = async |sql: &str| -> i64 { b.postgres().query_one(sql, &[]).await.unwrap().get(0) };
    let journals = "SELECT count(DISTINCT epoch) FROM epoch_journal";
    let end = async || {
        open_epoch::end_of_walk(b.postgres())
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(count("SELECT count(*) FROM open_epoch").await, 3);
    assert_eq!(count("SELECT count(*) FROM open_body").await, 1);
    assert_eq!(count(journals).await, 3);
    assert_eq!(count("SELECT count(*) FROM live_journal").await, 0);
    assert_eq!(bodies(&b).await, 10, "the bodies with a restored copy");
    assert_eq!(end().await, 1, "the epoch of `record` alone");

    let freed = b.store().free_stopped_writers(SystemTime::now()).await;
    let mut freed: Vec<(String, u64)> = freed
        .unwrap()
        .into_iter()
        .map(|(w, n)| (w.to_string(), n.unwrap()))
        .collect();
    freed.sort();
    let one = |writer: &str| (writer.to_owned(), 1);
    assert_eq!(freed, [one("bulk"), one("import:3"), one("live")]);
    assert_eq!(count("SELECT count(*) FROM open_body").await, 0);
    assert_eq!(count(journals).await, 3);
    // An import goes on without collect, and a client follows it.
    b.postgres()
        .execute(
            "INSERT INTO batch SELECT $1, 'import:9', now(), 1, 1, 1",
            &[&(W_MS + 60_000)],
        )
        .await
        .unwrap();
    let passed = end().await;
    assert_eq!(i64::try_from(passed).unwrap(), W_MS + 60_000);

    let done = b.writer().await.complete_journal().await.unwrap();
    let done: Vec<_> = done.iter().map(|d| (d.copies, d.not_found)).collect();
    let long = u64::try_from(long.entries.len()).unwrap();
    assert_eq!(done, [(0, 10), (0, 10), (0, long)]);
    assert_eq!(count("SELECT count(*) FROM open_epoch").await, 0);
    assert_eq!(count(journals).await, 0);
    assert_eq!(bodies(&b).await, 10);
    for (left, right) in [("events", "copy_changes"), ("copy_changes", "events")] {
        let alone =
            format!("SELECT count() FROM {left} LEFT ANTI JOIN {right} USING (created_at, id)");
        let alone: u64 = b.clickhouse().query(&alone).fetch_one().await.unwrap();
        assert_eq!(alone, 0, "{left} with none in {right}");
    }
    let arrived: u64 = b
        .clickhouse()
        .query("SELECT count() FROM by_arrival WHERE epoch > ?")
        .bind(passed)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(arrived, 0);
    clean(&target).await;
}

// Property: Ctrl-C ends a restore with exit 130 and says what is left. Before its first row the engines are still
// empty, and the same command restores the backup whole; once rows of the backup are there the text is that of the next
// restore: `a restore of <id> stopped here`. The plan comes first, before any table exists. Source of truth:
// docs/spec/cli.md#output and #exit-codes, the rows and tables of B by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_restore_says_what_it_left() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    let (b, c) = (TempDb::unmigrated().await, TempDb::unmigrated().await);
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &toml);

    // The stop comes with the plan, so the poll after it drops the restore.
    let (planned, stop) = tokio::sync::oneshot::channel();
    let mut planned = Some(planned);
    let mut begin = |plan: &Plan| {
        assert!(matches!(plan, Plan::Restore(doc) if doc.id == backup.id));
        planned.take().unwrap().send(()).unwrap();
    };
    let stop = async { stop.await.unwrap() };
    let e = restore::run_until(b.store(), &target, &r, &mut begin, stop)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 130, "{e}");
    assert!(e.to_string().contains("the engines are still empty"), "{e}");
    let doc = restore_into(&b, &target, &r).await;
    assert!(doc.ok, "{doc:?}");
    assert_eq!(counts(&b, &m).await, want(&m));

    // The stop comes once a table with no month is back: `relays` is restored before the PostgreSQL files.
    let stop = async { while rows_of(&c, "relay_urls").await == 0 {} };
    let e = restore::run_until(c.store(), &target, &r, &mut |_| {}, stop)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 130, "{e}");
    let stopped = format!("a restore of {} stopped here", backup.id);
    assert!(e.to_string().starts_with(&stopped), "{e}");
    let e = restore::run(c.store(), &target, &r).await.unwrap_err();
    assert!(
        e.exit_code() == 2 && e.to_string().starts_with(&stopped),
        "{e}"
    );
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup, "A target that does not answer"): a target that goes away during a restore ends
// the restore, and does not hold it for the 83 min that ClickHouse tries by itself. The collection of the restore gets an
// address that refuses the connection once the plan is there: exit 1, and the error is one of the restore: it names the
// partition, the answer, that nothing of the backup stays, the command that reads the target and the one that restores,
// with no byte of the secret. It ends at the first table with no month, so the same command then restores all. A backup
// that is gone from the target at a month (a disk that was taken away) is no damage: the restore ends, and says that it
// starts from the beginning. Source of truth: the address set here, where nothing listens, the files removed here, the
// rows of A, and the golden problem of the type.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_that_goes_away_ends_the_restore() {
    let a = TempDb::new().await;
    let own = OwnCollection::new(&a);
    let target = own.target(&a, SECRET).await;
    super::backup::insert(&a, DEC, 5, 0).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let out = Folder::new(&format!("{}_out", b.name()));
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = Restore {
        s3_tries: 4,
        ..plan_of(&backup.id, &toml)
    };

    // The plan comes after the write of the collection and before the first `RESTORE`.
    let mut away = |_: &Plan| {
        let set = own.set("url = 'http://127.0.0.1:1/bigbrotr-test/'");
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(set));
    };
    let e = restore::run_until(b.store(), &target, &r, &mut away, pending())
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let Error::RestoreFailed { detail, fix } = &e else {
        panic!("{e:?}")
    };
    for part in [
        "the restore of ",
        "Connection refused",
        "nothing of the backup stays in the engines",
    ] {
        assert!(detail.contains(part), "{part}: {detail}");
    }
    let again = format!("bigbrotr restore {}", backup.id);
    assert!(
        fix.contains("bigbrotr backup list") && fix.contains(&again),
        "{fix}"
    );
    assert!(!format!("{e:?}").contains(SECRET), "{e:?}");

    let doc = restore::run(b.store(), &target, &r).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    let count = "SELECT count() FROM events";
    let count = b.clickhouse().query(count).fetch_one::<u64>().await;
    assert_eq!(count.unwrap(), 5);

    // The backup is gone at a month: the tables with no month are in, so this record can only start again.
    let m = manifest(&target, &backup.id).await;
    let month = m.tables.iter().find(|e| e.table == "events").unwrap();
    let gone = [
        format!("{}/.backup", month.piece),
        format!("backups/{}/BACKUP.json", m.id),
    ];
    let c = TempDb::unmigrated().await;
    let r = plan_of(&backup.id, &toml);
    let mut away = |_: &Plan| {
        let delete = async {
            for file in &gone {
                target.delete(file).await.unwrap();
            }
        };
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(delete));
    };
    let e = restore::run_until(c.store(), &target, &r, &mut away, pending())
        .await
        .unwrap_err();
    let Error::RestoreFailed { detail, fix } = &e else {
        panic!("{e:?}")
    };
    // The golden problem of this type is this one.
    let golden = include_str!("../../../core/tests/problems.jsonl").lines();
    let mut golden = golden.map(|line| serde_json::from_str::<Value>(line).unwrap());
    let golden = golden
        .find(|p| p["type"] == "/docs/problems#restore-failed")
        .unwrap();
    let of_golden = |text: &str| text.replace(&backup.id, "2027-05-16T0911Z");
    assert_eq!(golden["detail"], of_golden(detail));
    assert_eq!(golden["fix"], serde_json::json!([of_golden(fix)]));
    clean(&target).await;
}
