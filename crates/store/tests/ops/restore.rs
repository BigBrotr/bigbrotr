//! `restore` from the service s3 of compose.yaml into a second database pair (docs/spec/deploy.md#restore). The pair
//! of the backup is A, the empty pair is B. The truths: the rows written into A here, the manifests at the target,
//! `count()` on B with SQL written here, `doctor` of B, and the login of a SQL user with the password of its secret file.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_store::Error;
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::{Point, run, run_with};
use bigbrotr_store::ops::restore::{self, Restore, RestoreDoc, SAMPLE};
use bigbrotr_store::ops::{Hooks, doctor};
use bigbrotr_store::ops::{Marks, OpsReport};
use bigbrotr_store::testkit::TempDb;

use super::backup::{DEC, NOV, clean, manifest, plan, start, target};
use super::record;

/// The record tables that `record` does not fill, given 3 rows each by `generateRandom` with a fixed seed: no check
/// of the record reads them, and a restore must bring them back like the others.
const RANDOM: [&str; 5] = [
    "checks",
    "rounds",
    "relay_state_log",
    "relay_canon",
    "hosts",
];

/// A folder of the test under the target folder of cargo, removed when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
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

/// The SQL user of the user step of a test, `u_<B>`, with its secret file in `secrets`, dropped when the test ends: SQL
/// users are global on the shared engine, so no test sets the password of `collect`, `census` or `reader`.
struct User {
    name: String,
    password: String,
    ch: clickhouse::Client,
}

impl User {
    fn new(b: &TempDb, secrets: &Folder) -> User {
        let name = format!("u_{}", b.name());
        let password = format!("pw{}", rand_hex());
        std::fs::write(
            secrets.0.join(format!("ch_{name}")),
            format!("{password}\n"),
        )
        .unwrap();
        User {
            name,
            password,
            ch: b.clickhouse().clone(),
        }
    }

    /// The answer of `SELECT 1` as this user with `password`.
    async fn logs_in(&self, password: &str) -> bool {
        let url = std::env::var("BB_TEST_CLICKHOUSE")
            .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
        let host = url.rsplit_once('@').map_or(url.as_str(), |(_, h)| h);
        let scheme = url.split_once("://").map_or("http", |(s, _)| s);
        clickhouse::Client::default()
            .with_url(format!("{scheme}://{host}"))
            .with_user(&self.name)
            .with_password(password)
            .query("SELECT 1")
            .fetch_one::<u8>()
            .await
            .is_ok()
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let (name, ch) = (self.name.clone(), self.ch.clone());
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(ch.query(&format!("DROP USER IF EXISTS `{name}`")).execute())
        })
        .join();
    }
}

fn rand_hex() -> String {
    use std::hash::{BuildHasher, RandomState};
    format!("{:016x}", RandomState::new().hash_one(std::process::id()))
}

/// A, with a record of 20 signed events in each of 2024-11 and 2024-12, a `config_log` row with provenance `all`, a
/// `prune_log` row `done`, two `samples` rows and 3 random rows in each table of `RANDOM`: every record table of v0.3
/// holds rows.
async fn seeded() -> TempDb {
    let a = TempDb::new().await;
    let mut events = synthetic_at(20, NOV + 1_000);
    events.extend(synthetic_at(20, DEC + 1_000));
    record(&a, &events).await;
    let ch = a.clickhouse();
    for sql in [
        "INSERT INTO config_log (at, config_hash, provenance, levels) VALUES (now64(3) - 86400 * 400, '', 'all', '{}')"
            .to_owned(),
        "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) \
         VALUES (1, now64(3), 'months', '[]', [], 'done', 3, 0, now64(3))"
            .to_owned(),
        format!(
            "INSERT INTO samples (relay, session, id, created_at, kind, claim, outcome, asked_at, ins) \
             VALUES (1, 1, unhex('{}'), {}, 1, 'known', 'served', now64(3), 20797), \
                    (1, 2, unhex('{}'), {}, 1, 'known', 'served', now64(3), 20797)",
            hex::encode(events[0].id.0),
            events[0].created_at,
            hex::encode(events[30].id.0),
            events[30].created_at
        ),
    ] {
        ch.query(&sql).execute().await.unwrap();
    }
    for table in RANDOM {
        let structure: String = ch
            .query(
                "SELECT arrayStringConcat(groupArray(concat('`', name, '` ', type)), ', ') FROM system.columns \
                 WHERE database = currentDatabase() AND table = ? AND default_kind NOT IN ('MATERIALIZED', 'ALIAS')",
            )
            .bind(table)
            .fetch_one()
            .await
            .unwrap();
        ch.query(&format!(
            "INSERT INTO {table} SELECT * FROM generateRandom('{}', 618, 8, 2) LIMIT 3",
            structure.replace('\'', "\\'")
        ))
        .execute()
        .await
        .unwrap();
    }
    a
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

fn plan_of<'a>(
    id: &'a str,
    secrets: &'a Folder,
    users: &'a [&'a str],
    config_out: &'a Path,
) -> Restore<'a> {
    Restore {
        id,
        secrets: &secrets.0,
        users,
        config_out,
        lock_wait: Duration::from_secs(5),
        sample: SAMPLE,
    }
}

async fn restore_into(b: &TempDb, target: &Target, r: &Restore<'_>) -> RestoreDoc {
    restore::run(b.store(), target, r).await.unwrap()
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
// table of v0.3, restored into an empty B whose SQL user takes a new password from its secret file: each partition of
// each table holds the rows of the manifest, each PostgreSQL table the rows of its file, `doctor` of B exits 0 with
// every invariant 0, the user logs in with the new password only, and neither the document, its text nor the query
// log of the server holds the password. Source of truth: the rows written into A, the manifest, count() on B, and
// the login of the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_verify_restores_counts() {
    let a = seeded().await;
    let target = target(&a).await;
    let since: u32 = a
        .clickhouse()
        .query("SELECT toUnixTimestamp(now())")
        .fetch_one()
        .await
        .unwrap();
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    let named: Vec<&str> = m.tables.iter().map(|e| e.table.as_str()).collect();
    for table in [
        "events",
        "sightings",
        "sessions",
        "samples",
        "relays",
        "hosts",
        "checks",
        "rounds",
        "relay_state_log",
        "relay_canon",
        "config_log",
        "prune_log",
        "schema_migrations",
    ] {
        assert!(
            named.contains(&table),
            "the manifest names no partition of {table}"
        );
    }
    assert!(m.tables.iter().all(|e| e.rows > 0), "{m:?}");

    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);
    let doc = restore_into(&b, &target, &r).await;
    assert!(doc.ok, "{doc:?}");
    assert_eq!(counts(&b, &m).await, want(&m));
    let pg = pg_rows(&b).await;
    for f in &m.postgres {
        let n = pg
            .iter()
            .find(|(t, _)| *t == f.table)
            .map(|(_, n)| *n)
            .unwrap();
        // restore's reconcile rebuilds cursors and copies relays and hosts; restore marks the days after the cut.
        if ["cursor", "relay", "host", "marked_day"].contains(&f.table.as_str()) {
            assert!(
                u64::try_from(n).unwrap() >= f.rows,
                "{}: {n} of {}",
                f.table,
                f.rows
            );
        } else {
            assert_eq!(u64::try_from(n).unwrap(), f.rows, "{}", f.table);
        }
    }
    assert_eq!(doc.orphans_removed, 0);
    assert_eq!(doc.scrub.checked, 40);
    assert_eq!(std::fs::read(&toml).unwrap(), b"[collect]\n");
    let report = OpsReport::Doctor(Box::new(
        doctor::run_with(b.store(), doctor::Args::waiting(Duration::ZERO))
            .await
            .unwrap(),
    ));
    assert_eq!(report.exit_code(), 0, "{report:?}");

    assert!(user.logs_in(&user.password).await);
    assert!(!user.logs_in("bigbrotr").await);
    let json = serde_json::to_string(&doc).unwrap();
    assert!(
        json.starts_with("{\"format\":\"bigbrotr.restore/1\",\"ok\":true,"),
        "{json}"
    );
    for text in [json, doc.render(Marks::PIPE)] {
        assert!(!text.contains(&user.password));
    }
    b.clickhouse()
        .query("SYSTEM FLUSH LOGS")
        .execute()
        .await
        .unwrap();
    let leaks: u64 = b
        .clickhouse()
        .query(&format!(
            "SELECT count() FROM system.query_log WHERE event_time >= toDateTime({since}) \
             AND position(hex(query), '{}') > 0",
            hex::encode_upper(&user.password)
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(leaks, 0, "the query log holds the password");
    clean(&target).await;
}

// Property (test `restore::refuses_non_empty`): ClickHouse with a row, or PostgreSQL with a row, is exit 2 and the
// engines are as before; a backup of a newer schema than this binary is exit 2 and changes nothing. Engines that
// `migrate` alone has filled count as empty: a restore stopped after its migrations runs again and passes. Source of
// truth: the rows and tables of B read before and after, and the manifest rewritten here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_non_empty() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::new().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);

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

    let mut newer = manifest(&target, &backup.id).await;
    let kept = newer.clone();
    newer.schema.clickhouse = 9_999;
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

    // B holds the tables of every migration and the rows that migrate itself writes, as after a restore killed after
    // its migrations: it runs again and passes.
    let doc = restore::run(b.store(), &target, &r).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    assert_eq!(counts(&b, &kept).await, want(&kept));
    // Now B holds rows: a second run, as after a restore killed in the middle of its partitions, is refused.
    let e = restore::run(b.store(), &target, &r).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(e.to_string().contains("is not empty"), "{e}");
    let Error::BackupRefused { fix, .. } = e else {
        panic!("{e}")
    };
    assert!(
        fix.contains("after a restore that stopped in the middle"),
        "{fix}"
    );
    clean(&target).await;
}

/// `events_without_sighting` of `doctor` on `db`.
async fn without_sighting(db: &TempDb) -> u64 {
    doctor::run_with(db.store(), doctor::Args::waiting(Duration::ZERO))
        .await
        .unwrap()
        .invariants
        .unwrap()
        .events_without_sighting
}

// Property (test `restore::removes_events_without_sighting`, docs/spec/data.md#write-chain "After a restore"): an
// event written after `sightings` was copied and before `events` is in the backup with no sighting; restore removes
// it, counts it in `orphans_removed`, and marks its insert day for each of the four locators; an event without a
// sighting on a later insert day whose provenance was `off` stays; without that one, `events_without_sighting` of
// `doctor` is 0. Source of truth: the two events planted here in the pause of the backup, and the cut
// (`epoch.ins` of the manifest).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn removes_events_without_sighting() {
    let a = seeded().await;
    let target = target(&a).await;
    let cut: i32 = a
        .postgres()
        .query_one("SELECT max(ins) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    let (orphan, later) = (
        synthetic_at(1, DEC + 50_000).remove(0),
        synthetic_at(1, DEC + 60_000).remove(0),
    );
    let off_from_ms = (i64::from(cut) + 1) * 86_400_000;
    let plant = async {
        for (e, ins) in [(&orphan, cut), (&later, cut + 1)] {
            a.clickhouse()
                .query(
                    "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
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
                .bind(ins)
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
    };
    let backup = run_with(
        a.store(),
        &target,
        plan(start()),
        Hooks::awaiting(Point::Counted("events"), plant),
    )
    .await
    .unwrap();
    let m = manifest(&target, &backup.id).await;
    assert_eq!(m.epoch.ins, Some(cut));

    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);
    let doc = restore_into(&b, &target, &r).await;
    assert_eq!(doc.orphans_removed, 1, "{doc:?}");
    let left: Vec<String> = b
        .clickhouse()
        .query("SELECT lower(hex(id)) FROM events WHERE id IN (unhex(?), unhex(?))")
        .bind(hex::encode(orphan.id.0))
        .bind(hex::encode(later.id.0))
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(left, [hex::encode(later.id.0)]);
    let marks: Vec<(String, i32)> = b
        .postgres()
        .query("SELECT tbl, ins FROM marked_day ORDER BY tbl, ins", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    for locator in ["by_author", "by_time", "id_index", "tags"] {
        assert!(marks.contains(&(locator.to_owned(), cut)), "{marks:?}");
        assert!(!marks.contains(&(locator.to_owned(), cut + 1)), "{marks:?}");
    }
    // `doctor` of v0.3 counts every event without a sighting, the day of provenance `off` too: the one it counts is the
    // event kept on that day. Without it the invariant is 0: the restore left no other.
    assert_eq!(without_sighting(&b).await, 1);
    b.clickhouse()
        .query("DELETE FROM events WHERE id = unhex(?)")
        .bind(hex::encode(later.id.0))
        .execute()
        .await
        .unwrap();
    assert_eq!(without_sighting(&b).await, 0);
    clean(&target).await;
}

// Property (test `restore::ids_above_stored`): the PostgreSQL files are older than the ClickHouse pieces: a relay and
// a session written into ClickHouse after the PostgreSQL copy are in the backup with ids that its sequences never
// gave. After the restore the next relay id and the next block of session ids are above every id in ClickHouse, and
// `doctor` counts no cursor beyond acknowledged and no sequence behind the data. Source of truth: the ids planted here
// in the pause of the backup, and the sequences of B read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ids_above_stored() {
    let a = seeded().await;
    let target = target(&a).await;
    let plant = async {
        for sql in [
            "INSERT INTO relays (id, url, network, host, norm_version, secret_path) \
             VALUES (5000, 'wss://late.example.com', 'clearnet', 0, 1, 0)",
            "INSERT INTO sessions (id, relay) VALUES (900000, 5000)",
        ] {
            a.clickhouse().query(sql).execute().await.unwrap();
        }
    };
    let backup = run_with(
        a.store(),
        &target,
        plan(start()),
        Hooks::awaiting(Point::Counted("sessions"), plant),
    )
    .await
    .unwrap();
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);
    restore_into(&b, &target, &r).await;
    let pg = b.postgres();
    let relay: i64 = pg
        .query_one("SELECT nextval(pg_get_serial_sequence('relay', 'id'))", &[])
        .await
        .unwrap()
        .get(0);
    let block: i64 = pg
        .query_one("SELECT nextval('session_id')", &[])
        .await
        .unwrap()
        .get(0);
    assert!(relay > 5000, "next relay id {relay}");
    assert!(block * 1_000 > 900_000, "next session block {block}");
    let doctor = doctor::run_with(b.store(), doctor::Args::waiting(Duration::ZERO))
        .await
        .unwrap();
    let inv = doctor.invariants.unwrap();
    assert_eq!(
        (
            inv.cursors_beyond_acknowledged,
            inv.identity_sequences_behind_data
        ),
        (0, 0),
        "{inv:?}"
    );
    clean(&target).await;
}

// Property (restricted): the SQL user `collect` cannot restore: its first DDL is refused, nothing of the backup is
// written into B, and the error is no success. Source of truth: the grants of migration 0001 and the rows of B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_user_cannot_restore() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::new().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);
    let collect = b.store_as("collect").await;
    assert!(restore::run(&collect, &target, &r).await.is_err());
    let rows: u64 = b
        .clickhouse()
        .query(
            "SELECT toUInt64(coalesce(sum(total_rows), 0)) FROM system.tables \
             WHERE database = currentDatabase() AND name != 'schema_migrations'",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert!(
        !user.logs_in(&user.password).await,
        "the user step did not run"
    );
    clean(&target).await;
}
