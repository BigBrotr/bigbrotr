//! `restore` from the service s3 of compose.yaml into a second database pair (docs/spec/deploy.md#restore). The pair
//! of the backup is A, the empty pair is B. The truths: the rows written into A here, the manifests at the target,
//! `count()` on B with SQL written here, `doctor` of B, and the login of a SQL user with the password of its secret file.

use std::future::pending;
use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use bigbrotr_core::nip19::{Coordinate, Input};
use bigbrotr_core::{Event, EventId, Kind};
use bigbrotr_replay::cases::Cases;
use bigbrotr_replay::fixtures::{keys, signed, synthetic_at};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::dedupe::Seen;
use bigbrotr_store::dedupe::fallback::Key;
use bigbrotr_store::disk::{DiskFreeMin, apply_engine_setting};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::lookup::{self, LookupError, Plan as ReadPath};
use bigbrotr_store::migrations::{
    self, BackupResult, CLICKHOUSE, Files, Migration, Mode, Options, migrate,
};
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{self, Scope, Verify};
use bigbrotr_store::ops::backup::{self, Point, list, run, run_with};
use bigbrotr_store::ops::prune::{self, Action};
use bigbrotr_store::ops::restore::{self, Restore, RestoreDoc, SAMPLE};
use bigbrotr_store::ops::{
    Facts, Halt, Hooks, LOCATORS, OpsCmd, OpsReport, Plan, REBUILT, doctor, rebuild, reconcile,
};
use bigbrotr_store::pg::rows::epoch_journal::{self, Entry, Journal, PART};
use bigbrotr_store::pg::rows::open_epoch::{self, BodyWriter};
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::Lane;
use bigbrotr_store::{Error, Report, Store, StoreCmd};
use clap::Parser;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::backup::{
    DEC, NOV, OwnCollection, SECRET, clean, credentials_file, lost, manifest, plan, start, target,
    target_url,
};
use super::compact::ROOM;
use super::governor::with_go_ahead;
use super::prune::{canon_loader, confirmed};
use super::rebuild::{actual, commit, expected, ok, states};
use super::{W_MS, clean_stop, copy, random_rows, record};

/// The record tables that `record` does not fill, given 3 rows each by `generateRandom` with a fixed seed: no check
/// of the record reads them, and a restore must bring them back like the others.
const RANDOM: [&str; 11] = [
    "checks",
    "rounds",
    "relay_state_log",
    "relay_canon",
    "hosts",
    "retention",
    "headline_log",
    "deletion_log",
    "kind_lists",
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

/// The SQL user of the user step of a test, `TempDb::own("step")`, with its secret file in `secrets`, dropped when the
/// test ends: SQL users are global on the shared engine, so no test sets the password of `collect`, `census` or
/// `reader`.
pub(crate) struct User {
    name: String,
    password: String,
    ch: clickhouse::Client,
}

impl User {
    pub(crate) fn new(b: &TempDb, secrets: &Folder) -> User {
        let name = b.own("step");
        let password = format!("pw{}", rand_hex());
        // The file rules of docs/spec/security.md#secrets: `write` leaves mode 0666 less the umask.
        let file = secrets.0.join(format!("ch_{name}"));
        std::fs::write(&file, format!("{password}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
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
/// `prune_log` row `done`, an import with id 3, two `samples` rows, a run of the ranking and 3 random rows in each table
/// of `RANDOM`: every record table holds rows.
pub(crate) async fn seeded() -> TempDb {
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
        "INSERT INTO imports (id, source, format) VALUES (3, 'jsonl:early', 'jsonl')".to_owned(),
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
        random_rows(&a, table).await;
    }
    super::backup::ranking_run(&a, 1, true).await;
    a
}

/// Gives the parts of `db` the number of a tenth change, more than any table of a restore here has blocks: the deletes of
/// `prune` and the change of `sessions` by an earlier restore write such parts.
pub(crate) async fn changed(db: &TempDb) {
    for table in ["events", "sightings", "transitions", "sessions"] {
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

fn plan_of<'a>(
    id: &'a str,
    secrets: &'a Folder,
    users: &'a [&'a str],
    config_out: &'a Path,
) -> Restore<'a> {
    Restore {
        id,
        from: None,
        confirm: Some(id),
        secrets: &secrets.0,
        users,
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
                 WHERE database = currentDatabase() AND name = 'canon'";
    assert_eq!(one(state).await, "LOADED");
    let loaded = "SELECT toString(arraySort(groupArray((relay, canonical)))) FROM canon";
    let written = "SELECT toString(arraySort(groupArray((r, c)))) FROM \
                   (SELECT toUInt64(relay) AS r, argMax(canonical, version) AS c FROM relay_canon GROUP BY r)";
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

/// The document of the restore of the backup `id` at `target` into a new empty pair, whose SQL user takes its password
/// from a secret file of the test.
pub(crate) async fn on_a_new_host(target: &Target, id: &str) -> RestoreDoc {
    let b = TempDb::unmigrated().await;
    onto(&b, target, id).await.unwrap()
}

/// The times at which collect read an address, one row a time, by the rows of the record and by `collect_span`
/// (docs/spec/data.md#collect-span).
pub(crate) const OF_ROWS: &str = "SELECT relay, started AS a, greatest(started, ended) AS b FROM sessions UNION ALL \
     SELECT relay, at, at FROM checks WHERE type IN ('open', 'read') AND method = 128 AND relay != 0";
pub(crate) const KEPT: &str = "SELECT relay, first_at AS a, last_at AS b FROM collect_span";

/// The first and the last of the times `from`, `OF_ROWS` or `KEPT`, for each address.
pub(crate) async fn read_times(db: &TempDb, from: &str) -> Vec<(u32, i64, i64)> {
    let sql = format!(
        "SELECT relay, toUnixTimestamp64Milli(min(a)), toUnixTimestamp64Milli(max(b)) FROM ({from}) \
         GROUP BY relay ORDER BY relay"
    );
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
}

/// The windows that the history sessions covered, by their insert day, by the rows of the record and by
/// `session_span` (docs/spec/data.md#session-span).
pub(crate) const SPANS_OF_ROWS: &str = "SELECT DISTINCT ins AS day, relay, t_from, t_to, found > 0 AS has_found FROM sessions \
     WHERE method IN ('req', 'neg') AND status != 'open' AND (t_from < t_to OR found > 0)";
pub(crate) const SPANS_KEPT: &str = "SELECT DISTINCT day, relay, s.1 AS t_from, s.2 AS t_to, s.4 AS has_found FROM session_span ARRAY JOIN spans AS s";

/// The rows of `from`, `SPANS_OF_ROWS` or `SPANS_KEPT`.
pub(crate) async fn spans(db: &TempDb, from: &str) -> Vec<(u16, u32, u64, u64, u8)> {
    let sql = format!("SELECT * FROM ({from}) ORDER BY ALL");
    db.clickhouse().query(&sql).fetch_all().await.unwrap()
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
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    restore::run(store, target, &plan_of(id, &secrets, &users, &toml)).await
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

/// The tables of both engines of a pair, and the schemas of its PostgreSQL database beside `public`.
async fn objects(db: &TempDb) -> (u64, i64, i64) {
    let ch: u64 = db
        .clickhouse()
        .query("SELECT count() FROM system.tables WHERE database = currentDatabase()")
        .fetch_one()
        .await
        .unwrap();
    let pg = db
        .postgres()
        .query_one(
            "SELECT (SELECT count(*) FROM pg_tables WHERE schemaname = 'public'), \
             (SELECT count(*) FROM pg_namespace WHERE nspname !~ '^pg_' \
              AND nspname NOT IN ('information_schema', 'public'))",
            &[],
        )
        .await
        .unwrap();
    (ch, pg.get(0), pg.get(1))
}

// Property (docs/spec/data.md#earlier-database, "A backup"): `restore` and `backup verify` take a backup only when
// its schema files are those of this binary. The manifest of a backup holds the fingerprints of both ledgers. A
// manifest with another fingerprint of the PostgreSQL file, and one with no fingerprint (a build before the key),
// are refused with exit 2 and a message that names the build of the backup and the command that makes one of this build;
// that of `restore` also names the way back to that build, for no other one can restore it, and that of `backup verify`
// does not, for that build refuses the record of this one,
// before anything is written: the empty pair B has no table in either engine, and the proof on A leaves no scratch
// schema and no proof row. Hostile: the pieces and the files of the backup are whole, and with its real manifest the
// same backup restores, so only the fingerprint decides. Source of truth: the ledgers of A, the manifest at the
// target, edited here, and the catalogs of both engines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_of_other_schema_files_is_refused() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let path = format!("backups/{}/BACKUP.json", backup.id);
    let real = target.get(&path).await.unwrap().unwrap();
    let written: serde_json::Value = serde_json::from_slice(&real).unwrap();
    let clickhouse: Vec<String> = a
        .clickhouse()
        .query("SELECT CAST(sha256 AS String) FROM schema_migrations ORDER BY version")
        .fetch_all()
        .await
        .unwrap();
    let postgres: Vec<String> = a
        .postgres()
        .query(
            "SELECT sha256::text FROM schema_migrations ORDER BY version",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        written["schema_files"],
        serde_json::json!({"clickhouse": clickhouse, "postgres": postgres, "statistics": {}})
    );

    let proofs = async || -> i64 {
        a.postgres()
            .query_one("SELECT count(*) FROM backup_proof", &[])
            .await
            .unwrap()
            .get(0)
    };
    let (proofs_before, a_before) = (proofs().await, objects(&a).await);
    let says = |reason: &str, fix: &str| {
        reason.contains("other schema files")
            && reason.contains(concat!("bigbrotr ", env!("CARGO_PKG_VERSION")))
            && fix.contains("bigbrotr backup run")
    };
    let of_its_build = |fix: &str| {
        fix.contains("no other build can")
            && fix.contains("compose.yaml.<version>, then: bigbrotr config env")
    };
    for case in ["another fingerprint", "no fingerprint", "other columns"] {
        let mut m = written.clone();
        match case {
            "another fingerprint" => {
                m["schema_files"]["postgres"][0] = serde_json::json!("0".repeat(64));
            }
            "no fingerprint" => {
                m.as_object_mut().unwrap().remove("schema_files");
            }
            _ => m["schema_files"]["statistics"]["kind_day"] = serde_json::json!("day Date"),
        }
        target
            .put(&path, serde_json::to_vec(&m).unwrap())
            .await
            .unwrap();

        let b = TempDb::unmigrated().await;
        let (secrets, out) = (
            Folder::new(&format!("{}_secrets", b.name())),
            Folder::new(&format!("{}_out", b.name())),
        );
        let toml = out.0.join("bigbrotr.toml.restored");
        let e = restore::run(
            b.store(),
            &target,
            &plan_of(&backup.id, &secrets, &[], &toml),
        )
        .await
        .unwrap_err();
        let refused = matches!(&e, Error::RestoreRefused { reason, fix } if says(reason, fix) && of_its_build(fix));
        assert!(refused && e.exit_code() == 2, "{case}: restore: {e}");
        assert_eq!(objects(&b).await, (0, 0, 0), "{case}: restore wrote");
        assert!(!toml.exists(), "{case}: restore wrote the configuration");

        let v = Verify {
            disk_free_min: DiskFreeMin::Bytes(1),
            lock_wait: Duration::from_secs(5),
            sample: SAMPLE,
            time: Duration::ZERO,
            daily: false,
        };
        let e = verify::run(a.store(), &target, Some(&backup.id), Scope::Next, &v)
            .await
            .map(|_| ())
            .unwrap_err();
        let refused = matches!(&e, Error::BackupRefused { reason, fix } if says(reason, fix) && !fix.contains("compose.yaml"));
        assert!(refused && e.exit_code() == 2, "{case}: backup verify: {e}");
        assert_eq!(objects(&a).await, a_before, "{case}: backup verify wrote");
        assert_eq!(proofs().await, proofs_before, "{case}");
    }

    target.put(&path, real).await.unwrap();
    let restored = on_a_new_host(&target, &backup.id).await;
    assert!(restored.ok, "{restored:?}");
    clean(&target).await;
}

// Property (test `backup_verify_restores_counts`, docs/spec/deploy.md#restore): a backup of A with rows in every record
// table, whose settings are no more those of the schema files because maintain wrote `disk_free_min` into them,
// restored into an empty B whose SQL user takes a new password from its secret file: each partition of each table holds
// the rows of the manifest, each PostgreSQL table the rows of its file, `job` beside them the mark of the restore and
// the time that the next NIP-85 signing comes after (docs/spec/nip85.md#signing), `doctor` of B exits 0 with every
// invariant 0 and no snapshot of the parts of A, whose block numbers are not those of B, `migrate` needs no backup
// before the next migration, the user logs in with the new password only, and neither the document, its text nor the
// query log of the server holds the password. The log is read once it holds the two statements that set the password:
// ClickHouse adds the row of a statement after its answer, so a missing row would pass unseen (#1935). Source of truth:
// the rows written into A, the manifest, count() on B, the login and the query log of the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_verify_restores_counts() {
    let a = seeded().await;
    let set = apply_engine_setting(a.store(), DiskFreeMin::Bytes(1)).await;
    assert!(set.unwrap().contains(&"sessions".to_owned()));
    let target = target(&a).await;
    let since: u32 = a
        .clickhouse()
        .query("SELECT toUnixTimestamp(now())")
        .fetch_one()
        .await
        .unwrap();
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
        "prune_kept",
        "prune_log",
        "prune_stats",
        "retention",
        "imports",
        "headline_log",
        "deletion_log",
        "kind_lists",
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
    // The restore merged the tables of which a start writes each row in doubt again (docs/spec/flow.md#doubt).
    for table in ["sessions", "transitions", "docs", "certs", "ip_info"] {
        assert_eq!(b.in_doubt(table).await, [""; 0], "{table}");
    }
    // No piece holds a table of the views: it is computed from the rows that came back.
    let there = read_times(&a, OF_ROWS).await;
    assert!(!there.is_empty() && !named.contains(&"collect_span"));
    assert_eq!(read_times(&a, KEPT).await, there);
    assert_eq!(read_times(&b, KEPT).await, there);
    let there = spans(&a, SPANS_OF_ROWS).await;
    assert!(!there.is_empty() && !named.contains(&"session_span"));
    assert_eq!(spans(&a, SPANS_KEPT).await, there);
    assert_eq!(spans(&b, SPANS_KEPT).await, there);
    assert!(!named.contains(&"check_day"));
    let pg = pg_rows(&b).await;
    for f in &m.postgres {
        let n = pg
            .iter()
            .find(|(t, _)| *t == f.table)
            .map(|(_, n)| *n)
            .unwrap();
        // restore's reconcile rebuilds cursors and copies relays and hosts; restore writes the state
        // of each locator.
        if ["cursor", "relay", "host"].contains(&f.table.as_str()) {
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

    assert!(user.logs_in(&user.password).await);
    assert!(!user.logs_in("bigbrotr").await);
    let json = serde_json::to_string(&doc).unwrap();
    assert!(
        json.starts_with("{\"format\":\"bigbrotr.restore/1\",\"ok\":true,"),
        "{json}"
    );
    assert!(!json.contains(&user.password));
    let set: Vec<String> = b
        .query_log(
            &format!(
                "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                 AND (startsWith(query, 'CREATE USER IF NOT EXISTS {0} ') OR startsWith(query, 'ALTER USER {0} '))",
                user.name
            ),
            2,
        )
        .await;
    assert_eq!(set.len(), 2, "the statements that set the password");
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

// Property: after a restore an alias counts with its canonical relay at the first read, before any change of the map. Source of
// truth: the two addresses, their sessions and the row of the map that the test writes into A.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alias_counts_with_its_relay() {
    let a = seeded().await;
    for sql in [
        "INSERT INTO sessions (id, relay, started, ended, status) SELECT number, number, now64(3), now64(3), 'ok' \
         FROM numbers(4000000001, 2)",
        "INSERT INTO relay_canon (relay, canonical, version) VALUES (4000000002, 4000000001, 4294967295)",
    ] {
        a.clickhouse().query(sql).execute().await.unwrap();
    }
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    restore_into(&b, &target, &plan_of(&backup.id, &secrets, &users, &toml)).await;
    let relays: Vec<(u32, u64)> = b
        .clickhouse()
        .query(
            "SELECT dictGetOrDefault(canon, 'canonical', toUInt64(relay), relay) AS r, count() FROM sessions \
             WHERE relay > 4000000000 GROUP BY r ORDER BY r",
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
    let b = TempDb::with_views().await;
    canon_loader(&b).await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);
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
    t.ok(!user.logs_in(&user.password).await, "the user step ran");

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

// Property (docs/spec/deploy.md#restore-room): a backup that takes more than the free space of ClickHouse is refused with
// exit 2 by the plan and by the restore, with both sizes and the command for a larger disk, and nothing is written: the
// same engines take the backup later. One that fits, on a disk with too little for the tables that are built again, has
// the number of what is missing in its plan, and restores. Source of truth: `system.disks`, the size of the tables with
// the policy `derived` in `system.parts` of A, and the sizes that the test writes into the manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_disk_with_no_room() {
    let a = TempDb::with_views().await;
    record(&a, &synthetic_at(20, NOV + 1_000)).await;
    clean_stop(&a).await;
    let target = target(&a).await;
    let id = run(a.store(), &target, plan(start())).await.unwrap().id;
    let m = manifest(&target, &id).await;
    let sql = "SELECT sum(bytes_on_disk) FROM system.parts WHERE database = currentDatabase() AND active \
               AND table IN (SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'derived')";
    let derived: u64 = a.clickhouse().query(sql).fetch_one().await.unwrap();
    assert!(derived > 0 && m.rebuilt_bytes > 0);
    let sql = "SELECT max(total_space) FROM system.disks";
    let disk: u64 = a.clickhouse().query(sql).fetch_one().await.unwrap();
    let write = async |m: &Manifest| {
        let json = serde_json::to_vec(m).unwrap();
        let path = format!("backups/{id}/BACKUP.json");
        target.put(&path, json).await.unwrap();
    };

    let b = TempDb::unmigrated().await;
    let mut large = m.clone();
    large.tables[0].bytes = 2 * disk;
    write(&large).await;
    let of_plan = restore::plan(b.store(), &target, &id, None).await;
    let of_run = onto(&b, &target, &id).await;
    for e in [of_plan.unwrap_err(), of_run.unwrap_err()] {
        let said = e.to_string();
        assert_eq!(e.exit_code(), 2, "{said}");
        assert!(
            matches!(&e, Error::RestoreRefused { fix, .. }
            if fix.contains("BIGBROTR_DATA") && fix.contains(&format!("--confirm={id}"))),
            "{e:?}"
        );
        assert!(said.contains("the disk of ClickHouse has"), "{said}");
    }

    let mut built = m.clone();
    built.rebuilt_bytes = 2 * disk;
    write(&built).await;
    let shown = restore::plan(b.store(), &target, &id, None).await.unwrap();
    assert!(shown.ok && shown.room.missing_bytes > disk, "{shown:?}");
    assert_eq!(shown.room.rebuilt_bytes, 2 * disk);
    assert!(onto(&b, &target, &id).await.unwrap().ok);
    clean(&target).await;
}

// Property (docs/spec/data.md#write-chain "After a restore"): an event in the backup with no sighting, as one written
// after `sightings` was copied and before `events`: restore removes it with its transition and counts it
// in `orphans_removed`. It looks for them in parts that fit half the memory of ClickHouse, at most 8 GB, as `doctor` does, so
// a large day does not stop a restore at its end. The events that have no sighting by design
// stay with their transitions, and `doctor` counts 0 `events_without_sighting` and exits 0: one on a later insert day
// whose provenance was `off`, and on the day of the first one an event that `prune_kept` names and one of a month whose
// sightings `prune --provenance` removed. Source of truth: the four events planted here in the pause of the backup, the
// `off` row planted with them, the rows of the two prunes, and the cut (`epoch.insert_day` of the manifest).
//
// Property: the PostgreSQL files are older than the ClickHouse pieces: a relay, a session and an import written into
// ClickHouse after the PostgreSQL copy are in the backup with ids that its sequences never gave. After the restore the
// next relay id, the next block of session ids and the next import id are above every id in ClickHouse, the next row of
// each table whose ids come from a sequence (an alias test that waits, a host, a relay, a job) takes an id above those
// loaded, and `doctor`
// counts no cursor beyond acknowledged and no sequence behind the data. A sighting of a later import with no `imports`
// row (the import was cut) makes `doctor` count the sequence, and `reconcile` moves it above that `src` once. Source of
// truth: the ids planted here in the pause of the backup, the catalog of B for the tables with a sequence, and the ids
// that B then gives. Restricted: the PostgreSQL user that restores owns the database and is no superuser.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_written_during_the_backup() {
    let a = seeded().await;
    let target = target(&a).await;
    let cut: i32 = a
        .postgres()
        .query_one("SELECT max(ins) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    let [orphan, later, kept, pruned] = [DEC + 50_000, DEC + 60_000, DEC + 70_000, NOV + 50_000]
        .map(|at| synthetic_at(1, at).remove(0));
    let off_from_ms = (i64::from(cut) + 1) * 86_400_000;
    // The backup lists the partitions when it starts: those of `transitions` are there by these rows.
    a.clickhouse()
        .query(
            "INSERT INTO transitions (created_at, id, relay, at, state, session) \
             SELECT created_at, id, 1, now64(3), 'gone', 1 FROM events \
             ORDER BY created_at, id LIMIT 1 BY _partition_id",
        )
        .execute()
        .await
        .unwrap();
    for sql in [
        format!(
            "INSERT INTO prune_kept SELECT {cut}, {}, unhex('{}')",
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
        for (e, ins) in [
            (&orphan, cut),
            (&later, cut + 1),
            (&kept, cut),
            (&pruned, cut),
        ] {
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
            a.clickhouse()
                .query(
                    "INSERT INTO transitions (created_at, id, relay, at, state, session) \
                     SELECT ?, unhex(?), 1, now64(3), 'gone', 1",
                )
                .bind(e.created_at)
                .bind(hex::encode(e.id.0))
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
            "INSERT INTO relays (id, url, network, host, norm_version, secret_path) \
             VALUES (5000, 'wss://late.example.com', 'clearnet', 0, 1, 0)",
            "INSERT INTO sessions (id, relay) VALUES (900000, 5000)",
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
        Hooks::awaiting(Point::Listed("sessions"), plant),
    )
    .await
    .unwrap();
    let m = manifest(&target, &backup.id).await;
    assert_eq!(m.epoch.insert_day, Some(cut));
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);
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

    t.case("an event without sighting");
    t.eq(doc.orphans_removed, 1);
    // How large the parts of this check are goes by its limit (`doctor::open_days_read_in_parts`).
    let counts: Vec<(String, String)> = b
        .query_log(
            "SELECT Settings['max_memory_usage'], assumeNotNull(toString(least(8000000000, intDiv(( \
                 SELECT toUInt64(value) FROM system.server_settings WHERE name = 'max_server_memory_usage'), 2)))) \
             FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
               AND startsWith(query, 'SELECT toUInt16(bitAnd(') AND has(tables, concat(current_database, '.events'))",
            1,
        )
        .await;
    t.ok(!counts.is_empty(), "the events are read in no parts");
    for (limit, half) in counts {
        t.eq(limit, half);
    }
    let planted = [&orphan, &later, &kept, &pruned].map(|e| hex::encode(e.id.0));
    for table in ["events", "transitions"] {
        let left: Vec<String> = b
            .clickhouse()
            .query(&format!(
                "SELECT lower(hex(id)) FROM {table} WHERE has(?, lower(hex(id))) ORDER BY indexOf(?, lower(hex(id)))"
            ))
            .bind(&planted[..])
            .bind(&planted[..])
            .fetch_all()
            .await
            .unwrap();
        t.eq(&left[..], &planted[1..]);
    }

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
    t.eq(after.invariants.unwrap().events_without_sighting, 0);
    b.known_by_the_rule().await;

    t.case("a relay, a session and an import above the sequences");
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
            "relay",
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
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
        (
            inv.cursors_beyond_acknowledged,
            inv.identity_sequences_behind_data,
        )
    };
    assert_eq!(behind().await, (0, 0));

    // After the check that `doctor` exits 0: this sighting has no event.
    t.case("a sighting of an import that was cut");
    b.clickhouse()
        .query("INSERT INTO sightings (id, relay, method, src) VALUES (repeat('a', 32), 5000, 'import', 60)")
        .execute()
        .await
        .unwrap();
    t.eq(behind().await, (0, 1));
    let moved = reconcile::sequences(b.store()).await.unwrap();
    let moved: Vec<(&str, i64, i64)> = moved
        .iter()
        .map(|m| (m.name.as_str(), m.from, m.to))
        .collect();
    t.eq(moved, [("import", 43, 61)]);
    t.eq(import().await, 61);
    t.eq(behind().await, (0, 0));
    t.ok(
        reconcile::sequences(b.store()).await.unwrap().is_empty(),
        "a second reconcile moved a sequence",
    );
    clean(&target).await;
}

// Property: `doctor --json` writes the start of the newest backup, the newest failed proof and the snapshot of the parts
// as integers of milliseconds, each `null` or absent before there is one; `BACKUP.json` writes the insert day of the last
// epoch as a date, `null` before the first epoch, and `restore` takes that backup and cuts at that day. A manifest whose
// day is a number, or no date, is no manifest. Source of truth: docs/spec/README.md#vocabulary ("local instant",
// "insert day"), the start given to the backup, the times read here from the rows of `backup_proof` and
// `part_snapshot`, and 2026-12-09, the day of the epoch that `record` writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn times_and_days_of_the_vocabulary() {
    let a = seeded().await;
    let target = target(&a).await;
    let store = a.store();
    let doctored = async || -> Value {
        let args = doctor::Args {
            target: Some(Ok(super::backup::target(&a).await)),
            ..doctor::Args::waiting(Duration::ZERO)
        };
        let doc = doctor::run_with(store, args).await.unwrap();
        serde_json::from_str(&super::json(&OpsReport::Doctor(Box::new(doc)))).unwrap()
    };
    let doc = doctored().await;
    assert_eq!(doc["backup"]["last_ok_ms"], Value::Null, "{doc}");
    assert_eq!(doc["backup"]["verify"]["last_failure_ms"], Value::Null);
    assert_eq!(doc.get("parts"), None);

    let at = start();
    let backup = run(store, &target, plan(at)).await.unwrap();
    super::doctor::snapshot(&a).await;
    let times = a
        .postgres()
        .query_one(
            "WITH failed AS (INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result) \
               VALUES ('events', '202411', 'x', 'pieces/events/202411/x', 1, '2026-12-10 11:12:13.456Z', 'fail') \
               RETURNING proven_at) \
             SELECT (extract(epoch FROM proven_at) * 1000)::bigint, \
               (SELECT (extract(epoch FROM max(at)) * 1000)::bigint FROM part_snapshot) FROM failed",
            &[],
        )
        .await
        .unwrap();
    let doc = doctored().await;
    assert_eq!(doc["backup"]["last_ok_ms"], at.div_euclid(60) * 60_000);
    assert_eq!(times.get::<_, i64>(0), 1_796_901_133_456);
    assert_eq!(
        doc["backup"]["verify"]["last_failure_ms"],
        1_796_901_133_456i64
    );
    assert_eq!(doc["parts"]["snapshot_ms"], times.get::<_, i64>(1));

    let path = format!("backups/{}/BACKUP.json", backup.id);
    let text = String::from_utf8(target.get(&path).await.unwrap().unwrap()).unwrap();
    let written: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(written["epoch"]["insert_day"], "2026-12-09");
    let restored = on_a_new_host(&target, &backup.id).await;
    assert!(restored.ok, "{restored:?}");

    for (day, reads) in [
        (serde_json::json!("2026-12-09"), true),
        (Value::Null, true),
        (serde_json::json!(20_796), false),
        (serde_json::json!("2026-12-9"), false),
        (serde_json::json!("2026-02-29"), false),
        (serde_json::json!(""), false),
    ] {
        let mut other = written.clone();
        other["epoch"]["insert_day"] = day.clone();
        let read = serde_json::from_value::<Manifest>(other);
        assert_eq!(read.is_ok(), reads, "{day}: {read:?}");
    }
    let mut earlier = written.clone();
    let epoch = earlier["epoch"].as_object_mut().unwrap();
    epoch.remove("insert_day");
    epoch.insert("ins".into(), 20_796.into());
    assert!(serde_json::from_value::<Manifest>(earlier).is_err());
    clean(&target).await;
}

// Property: a restore that cannot write `bigbrotr.toml.restored` stops while the engines are empty, so the same command
// runs again. A folder that is not there and a folder without the write right for this user are exit 2, a full disk is
// exit 1; each error names the file and its fix, and both engines have no table. With a folder that takes the file the
// same restore passes and the file is the one of the backup. Restricted: before that, a secret file `ch_<user>` that
// every user of the host may read stops the restore after the schema and before any row: exit 2, and the fix says all
// that the file needs (one line, the owner, mode 0600), never a byte of the password; with that mode the same restore
// passes and the user logs in. Source of truth: the tables and rows of B read with SQL, the bytes that the backup was
// given, the file rules of docs/spec/security.md#secrets, the login, and docs/spec/cli.md#exit-codes (1: a retry later
// can succeed; 2: it needs a change).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unwritable_config_stops_before_the_engines() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let mut t = Cases::default();
    let locked = out.0.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    for (toml, exit, says) in [
        (out.0.join("none/bigbrotr.toml.restored"), 2, "writable"),
        (locked.join("bigbrotr.toml.restored"), 2, "writable"),
        // A write to this device is the answer of a full disk (ENOSPC).
        (PathBuf::from("/dev/full"), 1, "free space"),
    ] {
        t.case(format!("the file of the configuration is {toml:?}"));
        let r = plan_of(&backup.id, &secrets, &users, &toml);
        let e = restore::run(b.store(), &target, &r).await.unwrap_err();
        assert_eq!(e.exit_code(), exit, "{toml:?}: {e}");
        assert!(e.to_string().contains(toml.to_str().unwrap()), "{e}");
        let (Error::RestoreRefused { fix, .. } | Error::RestoreFailed { fix, .. }) = &e else {
            panic!("{toml:?}: {e}")
        };
        assert!(fix.contains(says), "{toml:?}: {fix}");
        assert_eq!(tables(&b).await, (0, 0), "{toml:?}: restore wrote into B");
    }
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);

    t.case("every user may read the secret file");
    let file = secrets.0.join(format!("ch_{}", user.name));
    let mode = |m| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o644);
    let e = restore::run(b.store(), &target, &r).await.unwrap_err();
    t.eq(e.exit_code(), 2);
    let Error::RestoreRefused { reason, fix } = &e else {
        panic!("{e}")
    };
    t.ok(reason.contains(file.to_str().unwrap()), reason);
    for word in [
        "one line",
        "owned by the user that runs bigbrotr",
        "mode 0600",
    ] {
        t.ok(fix.contains(word), fix);
    }
    let shown = format!("{reason}{fix}").contains(&user.password);
    t.ok(!shown, "the error holds the password");
    let rows: u64 = b
        .clickhouse()
        .query("SELECT count() FROM events")
        .fetch_one()
        .await
        .unwrap();
    t.eq(rows, 0);

    t.case("both files are right");
    mode(0o600);
    let doc = restore_into(&b, &target, &r).await;
    assert!(doc.ok, "{doc:?}");
    assert_eq!(std::fs::read(&toml).unwrap(), b"[collect]\n");
    t.ok(user.logs_in(&user.password).await, "the user has no login");
    clean(&target).await;
}

// Property (hostile): a backup whose `config/bigbrotr.toml` is gone at the target restores all the same: `ok`, each
// partition holds the rows of the manifest, `config` is `null`, and no
// `bigbrotr.toml.restored` is written. `backup verify` of the same backup names the file before: exit 3, with the
// partition of the step and each PostgreSQL file proven, and `ok` once the file is back. Source of truth: the object
// deleted here at the target, the manifest, which still names it, and count() on B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_config_file_stops_no_restore() {
    let a = seeded().await;
    let collect = a.store().collect_lock().await.unwrap();
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    assert_eq!(m.config, ["config/bigbrotr.toml"]);
    let path = format!("backups/{}/config/bigbrotr.toml", backup.id);
    let file = target.get(&path).await.unwrap().unwrap();
    target.delete(&path).await.unwrap();

    let v = Verify {
        disk_free_min: DiskFreeMin::Bytes(1),
        lock_wait: Duration::from_secs(5),
        sample: SAMPLE,
        time: Duration::ZERO,
        daily: false,
    };
    let proof = async || {
        let ended = with_go_ahead(
            &a,
            &collect,
            verify::run(a.store(), &target, Some(&backup.id), Scope::Next, &v),
        );
        ended.await.unwrap().into_doc().unwrap()
    };
    let doc = proof().await;
    assert_eq!(doc.config_missing, ["config/bigbrotr.toml"]);
    assert!(
        doc.partitions.iter().all(|p| p.ok) && doc.postgres.iter().all(|p| p.ok),
        "{doc:?}"
    );
    let report = OpsReport::Backup(backup::Report::Verify(doc));
    assert_eq!(report.exit_code(), 3, "{report:?}");

    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let doc = restore_into(&b, &target, &plan_of(&backup.id, &secrets, &users, &toml)).await;
    assert!(doc.ok, "{doc:?}");
    assert_eq!(doc.config, None);
    assert!(!toml.exists());
    assert_eq!(counts(&b, &m).await, want(&m));

    target.put(&path, file).await.unwrap();
    let doc = proof().await;
    assert!(doc.ok && doc.config_missing.is_empty(), "{doc:?}");
    clean(&target).await;
}

/// The database commands as the binary parses them: `StoreCmd` is flattened into its tree.
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: StoreCmd,
}

/// The facts that the binary gives a command of an installation (`Facts`): the target of `BIGBROTR_BACKUP_URL`
/// (`None`: `--from` names it) and its credentials file, the secret files and the SQL user of the test, and the path
/// of `bigbrotr.toml.restored`.
pub(crate) fn facts(url: Option<String>, out: &Folder, secrets: &Folder, user: &User) -> Facts {
    let credentials = out.0.join("backup_credentials");
    credentials_file(&credentials);
    Facts {
        backup_url: url,
        credentials,
        secrets: secrets.0.clone(),
        users: vec![user.name.clone()],
        restored: out.0.join("bigbrotr.toml.restored"),
        ..Facts::default()
    }
}

/// `bigbrotr <args>` as the binary parses it and runs it on `store` (`main::store`: `StoreCmd::run`), with `facts`
/// in place of those of the environment. `Err` holds the exit code and the text that the binary prints: a usage error
/// of clap is 2; a store error its `exit_code`, its message and its fix.
pub(crate) async fn command(
    store: &Store,
    args: &[&str],
    facts: &Facts,
) -> Result<OpsReport, (u8, String)> {
    let mut cmd = Cli::try_parse_from(std::iter::once("bigbrotr").chain(args.iter().copied()))
        .map_err(|e| (u8::try_from(e.exit_code()).unwrap(), e.to_string()))?
        .cmd;
    match &mut cmd {
        StoreCmd::Ops(OpsCmd::Restore(a)) => a.facts = facts.clone(),
        StoreCmd::Ops(
            OpsCmd::Backup(backup::BackupCmd::List { facts: f, .. })
            | OpsCmd::Doctor { facts: f, .. },
        ) => *f = facts.clone(),
        _ => {}
    }
    match cmd.run(store).await {
        Ok(Report::Ops(report)) => Ok(report),
        Ok(doc @ (Report::Migrate(_) | Report::Sql(_))) => panic!("{args:?}: {doc:?}"),
        Err(e) => {
            let fix = match &e {
                Error::RestoreRefused { fix, .. }
                | Error::RestoreFailed { fix, .. }
                | Error::Interrupted { fix, .. }
                | Error::BackupNotFound { fix, .. } => fix.clone(),
                _ => String::new(),
            };
            Err((e.exit_code(), format!("{e} · {fix}")))
        }
    }
}

/// The tables of `db` in each engine, ClickHouse and PostgreSQL: engines that nothing wrote into have none.
pub(crate) async fn tables(db: &TempDb) -> (u64, i64) {
    let ch: u64 = db
        .clickhouse()
        .query("SELECT count() FROM system.tables WHERE database = currentDatabase()")
        .fetch_one()
        .await
        .unwrap();
    let pg: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_tables WHERE schemaname = current_schema()",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    (ch, pg)
}

// Property (#1691, docs/spec/deploy.md#restore step 6, on a new host): through the command as the binary parses and
// runs it, `backup list --from URL` on empty engines prints the document that `backup list` prints on A; a restore
// without `--confirm`, with the tag or another id as the confirmation, with an id or a URL that names no backup, with
// bytes that are no id or tag, with no target, or with a `--from` that is no target or is `file://` fails and writes
// nothing into the engines: exit 4 and the command that lists the backups where the id, the tag or the URL names no
// backup (docs/spec/cli.md#exit-codes), else exit 2, with the flag `--confirm=<id>` where the confirmation is missing
// or wrong (docs/spec/cli.md#backup: the id also when the command names the backup by its tag); then `restore <tag>
// --confirm=<id>` restores that backup, prints `bigbrotr.restore/1` with the keys of its schema, and a second restore
// by BIGBROTR_BACKUP_URL into the filled engines is refused, exit 2. Source of truth: the manifest at the target,
// `backup list` of A, the tables and rows of B read with SQL after each command, and the schema of `bigbrotr schema
// json restore` (`OpsCmd::DOCUMENTS`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restore_command_on_a_new_host() {
    let a = seeded().await;
    let target = target(&a).await;
    let url = target_url(&a);
    let tagged = backup::Run {
        tag: Some("pre-0.3.0".to_owned()),
        ..plan(start())
    };
    let backup = run(a.store(), &target, tagged).await.unwrap();
    let id = backup.id.as_str();
    let m = manifest(&target, id).await;
    let listed = list::page(&target, usize::MAX, None).await.unwrap();
    assert_eq!(listed.items.len(), 1);

    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let no_url = facts(None, &out, &secrets, &user);
    let s = b.store();

    let got = command(s, &["backup", "list", "--from", &url], &no_url)
        .await
        .unwrap();
    assert_eq!(got.exit_code(), 0);
    let OpsReport::Backup(backup::Report::List(doc)) = &got else {
        panic!("{got:?}")
    };
    assert_eq!(doc, &listed);
    assert_eq!(tables(&b).await, (0, 0), "backup list wrote into B");

    let confirm = format!("--confirm={id}");
    let empty = format!(
        "s3://{}",
        url.trim_start_matches("s3://").replacen('/', "/none_", 1)
    );
    // The error shows the target without the options of its URL.
    let not_found = |id: &str, url: &str| {
        format!(
            "no complete backup {id} at {}; nothing was changed · bigbrotr backup list names the complete backups",
            url.split('?').next().unwrap()
        )
    };
    // (arguments, exit code, words of the text)
    let cases: [(Vec<&str>, u8, String); 13] = [
        (vec!["restore", id, "--from", &url], 2, confirm.clone()),
        (
            vec!["restore", "pre-0.3.0", "--from", &url],
            2,
            confirm.clone(),
        ),
        (
            vec![
                "restore",
                "pre-0.3.0",
                "--confirm=pre-0.3.0",
                "--from",
                &url,
            ],
            2,
            confirm.clone(),
        ),
        (
            vec!["restore", id, "--confirm=2020-01-01T0000Z", "--from", &url],
            2,
            confirm.clone(),
        ),
        (
            vec![
                "restore",
                "pre-0.2.0",
                "--confirm=pre-0.2.0",
                "--from",
                &url,
            ],
            4,
            not_found("pre-0.2.0", &url),
        ),
        (
            vec![
                "restore",
                "2020-01-01T0000Z",
                "--confirm=2020-01-01T0000Z",
                "--from",
                &url,
            ],
            4,
            not_found("2020-01-01T0000Z", &url),
        ),
        (
            vec!["restore", id, &confirm, "--from", &empty],
            4,
            not_found(id, &empty),
        ),
        (
            vec!["restore", id, &confirm],
            2,
            "no backup target is set: BIGBROTR_BACKUP_URL in .env is empty".to_owned(),
        ),
        (
            vec!["restore", id, &confirm, "--from", "s3://Bad_Bucket/x"],
            2,
            "--from: the bucket name".to_owned(),
        ),
        // A file:// target is the folder that config env mounts from BIGBROTR_BACKUP_URL, never one of a flag.
        (
            vec!["restore", id, &confirm, "--from", "file:///mnt/elsewhere"],
            2,
            "--from takes an s3:// target".to_owned(),
        ),
        (
            vec!["restore", "x\u{1b}[2J", "--from", &url],
            2,
            "a backup id or tag is".to_owned(),
        ),
        (
            vec!["restore", id, "--confirm=../../x", "--from", &url],
            2,
            "a backup id or tag is".to_owned(),
        ),
        (vec!["restore"], 2, "<ID>".to_owned()),
    ];
    for (args, code, says) in cases {
        let Err((got, text)) = command(s, &args, &no_url).await else {
            panic!("{args:?} passed")
        };
        assert_eq!(got, code, "{args:?}: {text}");
        assert!(text.contains(&says), "{args:?}: {text}");
        assert_eq!(tables(&b).await, (0, 0), "{args:?} wrote into B");
        assert!(!no_url.restored.exists(), "{args:?}");
    }

    let got = command(
        s,
        &["restore", "pre-0.3.0", &confirm, "--from", &url],
        &no_url,
    )
    .await
    .unwrap();
    assert_eq!(got.exit_code(), 0, "{got:?}");
    let OpsReport::Restore(doc) = &got else {
        panic!("{got:?}")
    };
    assert_eq!(
        (doc.id.as_str(), doc.tag.as_deref()),
        (id, Some("pre-0.3.0"))
    );
    assert_eq!(counts(&b, &m).await, want(&m));
    assert_eq!(std::fs::read(&no_url.restored).unwrap(), b"[collect]\n");
    let json = serde_json::to_value(&got).unwrap();
    assert_eq!(json["format"], "bigbrotr.restore/1");
    let schema = OpsCmd::DOCUMENTS
        .iter()
        .find(|d| d.name == "restore" && d.major == 1)
        .map(|d| serde_json::to_value((d.schema)()).unwrap())
        .unwrap();
    let mut keys: Vec<&String> = json.as_object().unwrap().keys().collect();
    let mut properties: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    keys.sort();
    properties.sort();
    assert_eq!(keys, properties);

    let with_url = Facts {
        backup_url: Some(url.clone()),
        ..no_url.clone()
    };
    let Err((code, text)) = command(s, &["restore", id, &confirm], &with_url).await else {
        panic!("a second restore into the filled engines passed")
    };
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("is not empty"), "{text}");
    clean(&target).await;
}

// Property (review of PR #1721, must-fix 1): every BACKUP and RESTORE of a host names the one collection bb_backup, so
// while a `backup run` of the host is paused between two partitions, `backup list` and `restore <id>` with a
// `--from` other than its BIGBROTR_BACKUP_URL (another bucket, or a file:// target) are refused with exit 2, and the
// paused backup then ends with every partition of A in its manifest (with the refusal gone, the reviewer measured
// BACKUP_NOT_FOUND on the paused run); a `--from` equal to BIGBROTR_BACKUP_URL lists in the pause. The refusals come
// after it in the pause: a list of the right target after them would write A into the collection again before the
// backup goes on, if a list wrote it, and hide a refusal that wrote its target first (review of PR #1721 at 3709dac3).
// Hostile: a process whose `.env` names the other target (edited while maintain still backs up to A) runs
// `backup list` and `doctor` in the pause; they read that target through their own process and write
// no collection, so the backup still goes on to A (only a holder of the job lock writes it, docs/spec/deploy.md#backup).
// Source of truth: the backup's own result and manifest, the rows of A, and the list read again at the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn from_another_target_leaves_a_running_backup() {
    let a = seeded().await;
    let target = target(&a).await;
    let t0 = start();
    let first = run(a.store(), &target, plan(t0)).await.unwrap();
    let url = target_url(&a);
    let other = url.replacen("bigbrotr-test", "bigbrotr-other", 1);
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", a.name())),
        Folder::new(&format!("{}_out", a.name())),
    );
    let user = User::new(&a, &secrets);
    let host = facts(Some(url.clone()), &out, &secrets, &user);
    // New rows in 2024-12, so the second backup writes a piece of events and reaches the pause.
    super::backup::insert(&a, DEC, 3, 500).await;
    let probed = AtomicBool::new(false);
    let probe = async {
        let same = command(a.store(), &["backup", "list", "--from", &url], &host)
            .await
            .unwrap();
        let OpsReport::Backup(backup::Report::List(doc)) = same else {
            panic!("{same:?}")
        };
        assert_eq!(doc.items.len(), 1);
        for args in [
            vec!["backup", "list", "--from", &other],
            vec!["restore", &first.id, "--from", &other],
            vec!["backup", "list", "--from", "file:///backups"],
        ] {
            let Err((code, text)) = command(a.store(), &args, &host).await else {
                panic!("{args:?} passed while a backup runs")
            };
            assert_eq!(code, 2, "{args:?}: {text}");
            assert!(text.contains("another target"), "{args:?}: {text}");
        }
        // The other bucket does not exist: the reads fail or find nothing there, and that is all they may do.
        let edited = facts(Some(other.clone()), &out, &secrets, &user);
        for args in [&["backup", "list"][..], &["doctor"]] {
            let _ = command(a.store(), args, &edited).await;
        }
        probed.store(true, Ordering::SeqCst);
    };
    let second = run_with(
        a.store(),
        &target,
        plan(t0 + 60),
        Hooks::awaiting(Point::Copied("events"), probe),
    )
    .await
    .unwrap();
    assert!(probed.load(Ordering::SeqCst), "the backup never paused");
    let m = manifest(&target, &second.id).await;
    let parts: Vec<(String, String)> = a
        .clickhouse()
        .query(
            "SELECT DISTINCT table, partition_id FROM system.parts WHERE database = currentDatabase() AND active \
             AND table IN ('events', 'sightings') ORDER BY table, partition_id",
        )
        .fetch_all()
        .await
        .unwrap();
    for (table, partition) in &parts {
        assert!(
            m.tables
                .iter()
                .any(|e| &e.table == table && &e.partition == partition),
            "{table} {partition} is not in the manifest"
        );
    }
    let listed = list::page(&target, usize::MAX, None).await.unwrap();
    let ids: Vec<&str> = listed.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [second.id.as_str(), first.id.as_str()]);
    clean(&target).await;
}

// Property (race): two restores of one backup into the same empty engines at once, through the command: the job lock
// `backup` lets one in, which restores the backup once; the other, after it, finds the engines filled and is refused
// (exit 2), or ends at the lock wait (exit 1) while the first still runs. Never both, and never the rows twice.
// Source of truth: the manifest at the target and count() of each partition of B.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_restores_at_once() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let f = facts(Some(target_url(&a)), &out, &secrets, &user);
    let confirm = format!("--confirm={}", backup.id);
    let args = ["restore", backup.id.as_str(), confirm.as_str()];
    let (x, y) = tokio::join!(command(b.store(), &args, &f), command(b.store(), &args, &f));
    let (done, (code, text)) = match (x, y) {
        (Ok(done), Err(refused)) | (Err(refused), Ok(done)) => (done, refused),
        (x, y) => panic!("not one restore: {x:?} {y:?}"),
    };
    assert_eq!(done.exit_code(), 0, "{done:?}");
    match code {
        2 => assert!(text.contains("is not empty"), "{text}"),
        1 => assert!(text.contains("job lock backup"), "{text}"),
        other => panic!("exit {other}: {text}"),
    }
    assert_eq!(counts(&b, &m).await, want(&m));
    clean(&target).await;
}

// Property (race, #1876): while a restore runs, each read of the ledgers (as a role, `doctor`, `backup run` or
// `migrate` reads them) finds every migration of this binary applied: the restore puts the ledger of the backup in the
// place of the one that `migrate` wrote in one exchange, never through an empty ledger, which reads as schema 0000.
// After it, B holds the ledger of A and no other copy of it. B is a new host after a restore that stopped at its user
// step: its own `migrate` has run. Source of truth: the migration files of this binary (`migrate` in `Mode::Check`
// lists none pending) and the ClickHouse ledger of A, written at A's own `migrate`, before B's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ledger_whole_while_restoring() {
    let ledger = "SELECT version, name, CAST(sha256 AS String), toUnixTimestamp64Milli(applied) \
                  FROM schema_migrations ORDER BY version";
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::with_views().await;
    canon_loader(&b).await;
    let of_a: Vec<(u32, String, String, i64)> =
        a.clickhouse().query(ledger).fetch_all().await.unwrap();
    let of_b: Vec<(u32, String, String, i64)> =
        b.clickhouse().query(ledger).fetch_all().await.unwrap();
    assert_ne!(of_a, of_b, "A and B have one ledger before the restore");
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);

    let done = AtomicBool::new(false);
    let restoring = async {
        let doc = restore_into(&b, &target, &r).await;
        done.store(true, Ordering::SeqCst);
        doc
    };
    let reading = async {
        let mut reads = 0u64;
        while !done.load(Ordering::SeqCst) {
            let pending = migrate(b.store(), Mode::Check).await.unwrap();
            assert_eq!(
                pending,
                [],
                "read {reads} of the ledgers while the restore runs"
            );
            reads += 1;
        }
        reads
    };
    let (doc, reads) = tokio::join!(restoring, reading);
    assert!(doc.ok, "{doc:?}");
    assert!(reads > 0, "no read of the ledgers while the restore ran");
    let of_b: Vec<(u32, String, String, i64)> =
        b.clickhouse().query(ledger).fetch_all().await.unwrap();
    assert_eq!(of_b, of_a, "the ledger of B after the restore");
    let copies: u64 = b
        .clickhouse()
        .query(
            "SELECT count() FROM system.tables WHERE database = currentDatabase() \
             AND name LIKE 'schema_migrations%'",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(copies, 1, "a copy of the ledger is left beside it");
    clean(&target).await;
}

/// The names of the named collections of the engine that hold `part`.
async fn collections(db: &TempDb, part: &str) -> Vec<String> {
    db.clickhouse()
        .query("SELECT name FROM system.named_collections WHERE position(name, ?) > 0")
        .bind(part)
        .fetch_all()
        .await
        .unwrap()
}

// Property: `restore <tag> --dry-run` on the empty engines of a new host names the backup, its partitions and bytes,
// its PostgreSQL tables, both engines and that a restore is not to be stopped, needs no `--confirm`, and writes
// nothing: no table in either engine, no named collection and no `bigbrotr.toml.restored`. It refuses what the restore
// refuses, with the same exit code and text: a backup that is not there (4), and engines that hold a row (2). Source of
// truth: the manifest at the target, the versions that the engines answer, and the catalogs of both engines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dry_run_writes_nothing() {
    let a = seeded().await;
    let target = target(&a).await;
    let tagged = backup::Run {
        tag: Some("pre-0.3.0".to_owned()),
        ..plan(start())
    };
    let backup = run(a.store(), &target, tagged).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let (url, no_url) = (target_url(&a), facts(None, &out, &secrets, &user));
    let dry = ["restore", "pre-0.3.0", "--dry-run", "--from", &url];

    let got = command(b.store(), &dry, &no_url).await.unwrap();
    assert_eq!(got.exit_code(), 0);
    let json = serde_json::to_value(&got).unwrap();
    let version: String = b
        .clickhouse()
        .query("SELECT version()")
        .fetch_one()
        .await
        .unwrap();
    let bytes: u64 = m.tables.iter().map(|e| e.bytes).sum();
    assert!(bytes > 0);
    for (key, want) in [
        ("format", serde_json::json!("bigbrotr.restore.plan/1")),
        ("id", serde_json::json!(backup.id)),
        ("tag", serde_json::json!("pre-0.3.0")),
        ("partitions", serde_json::json!(m.tables.len())),
        ("bytes", serde_json::json!(bytes)),
        ("postgres_tables", serde_json::json!(m.postgres.len())),
    ] {
        assert_eq!(json[key], want, "{key}");
    }
    assert_eq!(json["engines"]["clickhouse"]["version"], version);
    assert_eq!(json["stop"]["state"], "not_safe");
    assert_eq!(tables(&b).await, (0, 0));
    assert!(!no_url.restored.exists());

    // The collection of the binary is one of the shared engine, so a target with a name of its own shows a write.
    let name = format!("bb_backup_{}", b.name());
    let own = super::backup::target(&a).await.in_collection(&name);
    restore::plan(b.store(), &own, &backup.id, None)
        .await
        .unwrap();
    assert_eq!(collections(&b, &name).await, Vec::<String>::new());
    assert_eq!(tables(&b).await, (0, 0));

    let missing = ["restore", "pre-0.2.0", "--dry-run", "--from", &url];
    let (code, text) = command(b.store(), &missing, &no_url).await.unwrap_err();
    assert_eq!(code, 4, "{text}");
    let full = facts(Some(url.clone()), &out, &secrets, &user);
    let (code, plan) = command(a.store(), &dry, &full).await.unwrap_err();
    let confirm = format!("--confirm={}", backup.id);
    let real = ["restore", "pre-0.3.0", &confirm, "--from", &url];
    let real = command(a.store(), &real, &full).await;
    assert_eq!((code, plan), real.unwrap_err());
    assert_eq!(code, 2);
    clean(&target).await;
}

// Property: a restore that a person stops once `sightings` came back leaves a part of the backup, and no command takes it
// for a record: the same restore and its `--dry-run` exit 2 with `a restore of <id> stopped here` and the steps to
// start again; `doctor` exits 3 with that problem, and `backup run` and `whole`, the check of `migrate`, exit 2, and
// nothing is written at the target. While the job lock `backup` is held, as by a restore that runs, the dry run says
// that it runs, and `doctor` gives a warning. A new pair of engines restores the backup whole and leaves no mark:
// `doctor` there finds no problem. The state of each locator
// is `rebuilding` on both pairs: it is written with the first rows. Source of truth: docs/spec/cli.md#backup, the rows
// of B by SQL, the files at the target, the lock taken here with the SQL of docs/spec/data.md#postgresql.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopped_restore_is_named() {
    let a = seeded().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let m = manifest(&target, &backup.id).await;
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);
    let stop = async { while rows_of(&b, "sightings").await == 0 {} };
    let e = restore::run_until(b.store(), &target, &r, &mut |_| {}, stop)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 130, "{e}");
    for tbl in REBUILT {
        assert_eq!(states(&b, tbl).await, ok("rebuilding"), "{tbl:?}");
    }

    let stopped = format!("a restore of {} stopped here", backup.id);
    for e in [
        restore::run(b.store(), &target, &r).await.unwrap_err(),
        restore::plan(b.store(), &target, &backup.id, None)
            .await
            .unwrap_err(),
    ] {
        assert_eq!(e.exit_code(), 2, "{e}");
        assert!(e.to_string().starts_with(&stopped), "{e}");
        let Error::RestoreRefused { fix, .. } = e else {
            panic!("{e}")
        };
        for step in [
            "docker compose down",
            "BIGBROTR_DATA",
            "bigbrotr config env",
        ] {
            assert!(fix.contains(step), "{fix}");
        }
    }
    let checked = async || {
        let args = doctor::Args::waiting(Duration::ZERO);
        let doc = doctor::run_with(b.store(), args).await.unwrap();
        doc.findings
            .into_iter()
            .find(|f| f.key == "data")
            .map(|f| (f.severity, f.detail))
    };
    let e = restore::whole(b.store()).await.unwrap_err();
    assert!(
        e.exit_code() == 2 && e.to_string().starts_with(&stopped),
        "{e}"
    );
    let (severity, detail) = checked().await.unwrap();
    assert_eq!(severity, doctor::Severity::Problem);
    assert!(detail.starts_with(&stopped), "{detail}");
    let files = super::backup::files(&target).await.len();
    let e = run(b.store(), &target, plan(start() + 60))
        .await
        .unwrap_err();
    assert!(
        e.exit_code() == 2 && e.to_string().starts_with(&stopped),
        "{e}"
    );
    assert_eq!(super::backup::files(&target).await.len(), files);

    b.postgres()
        .execute("SELECT pg_advisory_lock(hashtext('backup')::bigint)", &[])
        .await
        .unwrap();
    let e = restore::plan(b.store(), &target, &backup.id, None)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("runs here now"), "{e}");
    let e = restore::whole(b.store()).await.unwrap_err();
    assert!(e.to_string().contains("runs here now"), "{e}");
    let (severity, detail) = checked().await.unwrap();
    assert_eq!(severity, doctor::Severity::Warning);
    assert!(detail.contains("runs here now"), "{detail}");

    let c = TempDb::unmigrated().await;
    let toml = out.0.join("again.toml");
    let doc = restore_into(&c, &target, &plan_of(&backup.id, &secrets, &users, &toml)).await;
    assert!(doc.ok, "{doc:?}");
    assert_eq!(counts(&c, &m).await, want(&m));
    assert!(!pg_rows(&c).await.iter().any(|(t, _)| t == "restore_mark"));
    for tbl in REBUILT {
        assert_eq!(states(&c, tbl).await, ok("rebuilding"), "{tbl:?}");
    }
    restore::whole(c.store()).await.unwrap();
    clean(&target).await;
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
// cut of the backup is the day of the lane that is behind, so the restore removes that body, as no sighting of it came.
// After a clean stop no such epoch exists, and the cut is the newest day. Source of truth: the body planted here with
// its insert day, the `batch` rows by hand, docs/spec/data.md#write-chain ("After a restore").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cut_is_the_day_of_the_lane_behind() {
    let a = TempDb::with_views().await;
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
            "INSERT INTO batch SELECT 2, 'bulk', w, ins, 0, 1 FROM batch WHERE epoch = 1; \
             UPDATE collect_stop SET clean = false",
        )
        .await
        .unwrap();
    a.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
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
            ReadPath::IdIndex => "by id",
            ReadPath::Address => "by address",
            ReadPath::Scan => "by scan",
        },
        Err(LookupError::IndexIncomplete(_)) => "incomplete",
        Err(LookupError::NotFound) => "not found",
        Err(e) => panic!("{e}"),
    }
}

// Property: after a restore, an event that arrived 30 days before the cut of the backup answers "index incomplete", by
// its id and by its address (its sightings are read through `id_index`), and so does an id that no event has.
// After a whole rebuild of each locator the old event is found both ways and the unknown id is "not found". The backup
// holds the state `ok` of `id_index`, which says nothing of the empty tables of the new host. Source of truth: docs/spec/deploy.md#restore (step 8),
// docs/spec/api.md#res-event (an id not in `id_index` while it is incomplete), and the two events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_day_is_never_not_found() {
    let (a, old, new) = old_and_new().await;
    rebuilt(&a, Locator::IdIndex).await;
    assert_eq!(states(&a, Locator::IdIndex).await, ok("ok"));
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

// Property: after a restore the state of each of the five locators is `rebuilding`, in PostgreSQL and in its copy;
// `doctor` exits 0 with one warning that names the locators left, and maintain. A second restore into the same
// engines is refused and changes no state. The whole rebuild of a locator ends its own state while the others wait; after the last
// one `doctor` finds nothing. Source of truth: docs/spec/deploy.md#restore (step 8),
// docs/spec/statistics.md#rebuild ("Locators"), docs/spec/data.md#locators, and the build from `events` by the
// SQL of `rebuild::expected`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn locators_state_ends_by_whole_rebuild() {
    let (a, _, _) = old_and_new().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    onto(&b, &target, &backup.id).await.unwrap();

    let open = async || {
        let mut open = Vec::new();
        for tbl in REBUILT {
            let state = states(&b, tbl).await;
            assert!([ok("ok"), ok("rebuilding")].contains(&state), "{state:?}");
            if state != ok("ok") {
                open.push(tbl);
            }
        }
        open
    };
    let warned = async || -> Vec<String> {
        let args = doctor::Args {
            full: true,
            ..doctor::Args::waiting(Duration::ZERO)
        };
        let doc = doctor::run_with(b.store(), args).await.unwrap();
        assert!(doc.ok, "{:?}", doc.findings);
        let mut named = Vec::new();
        for f in doc.findings {
            assert_eq!(
                (f.key.as_str(), f.severity),
                ("derived", doctor::Severity::Warning)
            );
            let (locators, rest) = f.detail.split_once(" not complete").unwrap();
            assert!(rest.contains("\"index incomplete\""), "{rest}");
            assert!(rest.contains("maintain rebuilds each one whole"), "{rest}");
            let logs = "docker compose logs maintain --tail 50";
            assert_eq!(f.fix, ["docker compose up -d --no-recreate maintain", logs]);
            named.extend(locators.split(", ").map(str::to_owned));
        }
        named
    };
    let names =
        |left: &[Locator]| -> Vec<String> { left.iter().map(|l| l.as_str().to_owned()).collect() };
    assert_eq!(open().await, REBUILT);
    assert_eq!(warned().await, names(&REBUILT));
    let e = onto(&b, &target, &backup.id).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert!(e.to_string().contains("is not empty"), "{e}");
    assert_eq!(open().await, REBUILT);

    for (i, tbl) in REBUILT.into_iter().enumerate() {
        rebuilt(&b, tbl).await;
        let left = &REBUILT[i + 1..];
        assert_eq!(open().await, left, "{tbl:?}");
        assert_eq!(warned().await, names(left), "{tbl:?}");
        assert_eq!(actual(&b, tbl).await, expected(&b, tbl, "1").await);
    }
    clean(&target).await;
}

// Property: a restore brings back `batch` and no row of `by_arrival`, so the end of the walk is that of the backup and the
// table is empty: the look that the walk by arrival takes is not complete then, nor while a rebuild of the table runs, nor
// after one that stopped. After the whole rebuild it is, and every restored event has a row at or below the end of the
// walk. `doctor` names `by_arrival`. Source of truth: docs/spec/api.md#read-paths (a list that walks
// an incomplete table is `503 index-incomplete`; `incomplete::arrival_waits_for_its_rebuild` of the query core reads the
// page), the events written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arrival_walk_waits_for_its_rebuild() {
    let (a, old, new) = old_and_new().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    onto(&b, &target, &backup.id).await.unwrap();
    let doctor = doctor::run_with(b.store(), doctor::Args::waiting(Duration::ZERO))
        .await
        .unwrap();
    let named = |f: &doctor::Finding| f.key == "derived" && f.detail.contains("by_arrival");
    assert!(doctor.findings.iter().any(named), "{:?}", doctor.findings);

    let coordination = Coordination::connect(&b.postgres_url()).await.unwrap();
    let look = async || coordination.look(Locator::ByArrival).await.unwrap();
    let rows = async || -> Vec<(u64, String)> {
        b.clickhouse()
            .query("SELECT epoch, lower(hex(id8)) FROM by_arrival FINAL ORDER BY epoch, id8")
            .fetch_all()
            .await
            .unwrap()
    };
    assert_eq!(coordination.end_of_walk().await.unwrap(), Some(2));
    assert!(rows().await.is_empty());
    assert!(look().await.complete().is_err());
    let collect = b.store().collect_lock().await.unwrap();
    for hooks in [
        Hooks::awaiting(rebuild::Step::Month(1), async {
            assert!(look().await.complete().is_err());
        }),
        Hooks::killed(rebuild::Step::Month(1)),
        Hooks::default(),
    ] {
        let stops = matches!(hooks.halt, Some(Halt::Kill(_)));
        let mut progress = |_: &rebuild::MonthDone| ();
        let run = rebuild::run_with(b.store(), Locator::ByArrival, ROOM, &mut progress, hooks);
        with_go_ahead(&b, &collect, run).await.unwrap();
        assert_eq!(look().await.complete().is_err(), stops);
        super::rebuild::lock_free(&b, Locator::ByArrival).await;
    }
    let row = |epoch, e: &Event| (epoch, hex::encode(&e.id.0[..8]));
    assert_eq!(rows().await, [row(1, &old), row(2, &new)]);
    clean(&target).await;
}

// Property: a backup taken while both lanes of collect have an epoch in flight, each with its bodies written and its
// sightings not, holds two open numbers and two journal rows. The restore removes those bodies, as it brings no
// sighting of them, and the walk by arrival ends below both numbers. maintain releases both, as no collect runs, and
// keeps the journal rows. The next start of collect finds no body of either row, so it writes no sighting and no
// `by_arrival` row, and leaves no open number and no journal row: no body without a sighting and no sighting without
// its body, in either lane. An epoch of three journal rows comes back whole, and an epoch that waited for a sync of the
// first host does not. An open block of an import comes back with the keys of its bodies, so maintain ends it too. Source of truth: the events of the epochs, `batch`, `open_epoch` and the two journals by SQL,
// docs/spec/flow.md#epoch-number (rules 3 and 4) and docs/spec/data.md#write-chain ("After a restore").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_numbers_of_both_lanes() {
    let a = TempDb::with_views().await;
    let events = synthetic_at(30, DEC + 1_000);
    let (relays, _) = record(&a, &events[..10]).await;
    a.revoke_insert("sightings").await;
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
        ins: 20_796,
        entries: (0..u64::try_from(2 * PART + 1).unwrap())
            .map(|created_at| Entry {
                kind: 1,
                pubkey: [7; 32],
                created_at,
                id: Sha256::digest(created_at.to_le_bytes()).into(),
                relay: relays[0].0,
                method: 1,
                first_seen: W_MS,
                level: 30,
            })
            .collect(),
        samples: Vec::new(),
    };
    let written = epoch_journal::write(&mut super::doctor::pg_session(&a).await, &long).await;
    let written = written.unwrap().unwrap();
    let unsynced = "INSERT INTO live_journal (epoch, part, parts, ins, acked, whole) VALUES (1, 0, 1, 20796, true, '')";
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
    assert_eq!(bodies(&b).await, 10, "the bodies with a restored sighting");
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
    let done: Vec<_> = done.iter().map(|d| (d.sightings, d.not_found)).collect();
    let long = u64::try_from(long.entries.len()).unwrap();
    assert_eq!(done, [(0, 10), (0, 10), (0, long)]);
    assert_eq!(count("SELECT count(*) FROM open_epoch").await, 0);
    assert_eq!(count(journals).await, 0);
    assert_eq!(bodies(&b).await, 10);
    for (left, right) in [("events", "sightings"), ("sightings", "events")] {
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

/// Restores, into a new pair, a backup of a record with a `derived` row for each name of `tables`: the pair, the
/// document and the rows of `job` (name, args, state) in the order of the names.
async fn with_derived(tables: &[&str]) -> (TempDb, RestoreDoc, Vec<(String, String, String)>) {
    let (a, _, _) = old_and_new().await;
    for tbl in tables {
        a.postgres()
            .execute(
                "INSERT INTO derived (tbl, done_ins, state, updated) VALUES ($1, 20000, 'ok', now())",
                &[tbl],
            )
            .await
            .unwrap();
    }
    let failed = "INSERT INTO job (name, state, checkpoint) VALUES ('failed:kind_day', 'done', '{\"day\": {}}')";
    a.postgres().batch_execute(failed).await.unwrap();
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let doc = Box::pin(onto(&b, &target, &backup.id)).await.unwrap();
    clean(&target).await;
    let left = "SELECT count(*) FROM job WHERE name LIKE 'failed:%'";
    let left: i64 = b.postgres().query_one(left, &[]).await.unwrap().get(0);
    assert_eq!(left, 0, "a failure of before the backup");
    let rows = b
        .postgres()
        .query(
            "SELECT name, args::text, state FROM job WHERE name LIKE 'rebuild:%' ORDER BY name",
            &[],
        )
        .await
        .unwrap();
    let rows = rows.iter().map(|r| (r.get(0), r.get(1), r.get(2)));
    (b, doc, rows.collect())
}

// Property (#2539): a restore queues one rebuild of each statistics table that the backup names in `derived`, and none of
// a locator (its state asks for the rebuild) or of the runs of the ranking and the log of the headline (no rebuild makes
// them again); `statistics_queued` names the same tables. Each of these is empty now, so its row says `rebuilding` and no
// day in both engines, and the rows of the others stay as the backup has them. A name that the schema does not have as a
// table queues nothing, and the document names it apart. A statistic that had failed when the backup was made is not failed
// after it. Source of truth: the row "a restore" of the triggers in
// docs/spec/statistics.md#rebuild, the rows of `job`, `derived` and `derived_state` by SQL, the names written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queues_statistics_rebuild() {
    let rows = ["relay_day", "id_index", "rank_runs", "current"];
    let more = ["rank", "headline_log", "kind_day", "gone_since"];
    let (b, doc, jobs) = with_derived(&[&rows[..], &more[..]].concat()).await;
    let cause = r#"{"cause": "restore"}"#.to_owned();
    let queued = |tbl: &str| (format!("rebuild:{tbl}"), cause.clone(), "queued".to_owned());
    let statistics = ["current", "kind_day", "relay_day"];
    assert_eq!(jobs, statistics.map(queued));
    assert_eq!(doc.statistics_queued, statistics);
    assert_eq!(doc.statistics_unknown, ["gone_since"]);
    let of = "tbl IN ('current', 'headline_log', 'kind_day', 'rank', 'relay_day') ORDER BY tbl";
    let sql = format!("SELECT tbl, done_ins, state FROM derived WHERE {of}");
    let held = b.postgres().query(&sql, &[]).await.unwrap();
    let held: Vec<(String, i32, String)> = held
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    let row = |tbl: &str, day, state: &str| (tbl.to_owned(), day, state.to_owned());
    let lost = statistics.map(|tbl| row(tbl, 0, "rebuilding"));
    let [current, kind_day, relay_day] = lost.clone();
    let [log, rank] = ["headline_log", "rank"].map(|tbl| row(tbl, 20_000, "ok"));
    assert_eq!(held, [current, log, kind_day, rank, relay_day]);
    let sql = format!(
        "SELECT toString(tbl), toInt32(done_ins), toString(state) FROM derived_state FINAL WHERE {of}"
    );
    let copied: Vec<(String, i32, String)> = b.clickhouse().query(&sql).fetch_all().await.unwrap();
    assert_eq!(copied, lost);
}

// Property (#2539, edge: no statistics): a backup with no statistics table in `derived` queues no job. Source of truth: docs/spec/cli.md#backup, the rows of `job` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_statistics_no_row() {
    let (_b, doc, jobs) = with_derived(&["id_index", "headline_log"]).await;
    assert_eq!(jobs, []);
    assert!(doc.statistics_queued.is_empty() && doc.statistics_unknown.is_empty());
}

// Property (#2539): a name of `derived` that no rebuild makes stays in the document as the backup wrote it, and the
// document validates against the committed schema with no key beyond it. Source of truth:
// crates/store/schemas/restore-1.json.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn document_names_statistics() {
    let (_b, doc, _) = with_derived(&["kind_day", "gone\u{1b}[2J"]).await;
    assert_eq!(doc.statistics_queued, ["kind_day"]);
    assert_eq!(doc.statistics_unknown, ["gone\u{1b}[2J"]);
    let schema = super::backup::committed("restore-1.json");
    let text = super::json(&OpsReport::Restore(Box::new(doc)));
    let value: Value = serde_json::from_str(&text).unwrap();
    let errors = super::schema_errors(&schema, &schema, &value, "restore-1.json");
    assert_eq!(errors, Vec::<String>::new(), "{text}");
}

// Property (edge: an empty backup): a backup of an installation with no event restores; an id that no event has answers
// "index incomplete" until the whole rebuild of `id_index`, which has no month to read, and "not found" after it.
// Source of truth: docs/spec/deploy.md#restore (step 8), the record with no row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_backup_waits_for_the_rebuild() {
    let a = TempDb::with_views().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let doc = onto(&b, &target, &backup.id).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    let unknown = Input::Event(EventId([0xab; 32]));
    assert_eq!(answer(&b, &unknown).await, "incomplete");
    rebuilt(&b, Locator::IdIndex).await;
    assert_eq!(answer(&b, &unknown).await, "not found");
    clean(&target).await;
}

// Property (docs/spec/deploy.md#first-change): the first prune of a restored installation removes what it says, though the
// parts have the number of a later change of A. Of one that an earlier build restored, it says that ClickHouse did not
// delete the rows, and it is not done; a start of ClickHouse, which loads each table, cures it, and the prune goes on.
// Source of truth: the rows under the id of each event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_prune_after_a_restore() {
    let a = seeded().await;
    changed(&a).await;
    let target = target(&a).await;
    let id = run(a.store(), &target, plan(start())).await.unwrap().id;
    let b = TempDb::unmigrated().await;
    onto(&b, &target, &id).await.unwrap();
    rebuilt(&b, Locator::IdIndex).await;
    let ch = b.clickhouse();
    let rows = async |table: &str, e: &Event| -> u64 {
        let sql = format!("SELECT count() FROM {table} WHERE id = unhex(?)");
        let rows = ch.query(&sql).bind(hex::encode(e.id.0)).fetch_one();
        rows.await.unwrap()
    };
    let of_a = synthetic_at(20, NOV + 1_000);
    let (first, second) = (&of_a[0], &of_a[1]);
    assert!(rows("events", first).await > 0 && rows("sightings", first).await > 0);
    confirmed(b.store(), Action::Id(first.id)).await;
    for table in ["events", "sightings"] {
        assert_eq!(rows(table, first).await, 0, "{table}");
    }

    // The new table of a `RESTORE`, as it was before `restore` made the engine load it.
    let session = ch.clone().with_setting("session_id", b.name());
    for sql in [
        "BACKUP TABLE events TO Memory('events')",
        "DROP TABLE events SYNC",
        "RESTORE TABLE events FROM Memory('events')",
    ] {
        session.query(sql).execute().await.unwrap();
    }
    let action = Action::Id(second.id);
    let name = action.name();
    let e = prune::apply(b.store(), action, Some(&name), false)
        .await
        .unwrap_err();
    assert!(matches!(e, Error::NotDeleted { table: "events" }), "{e}");
    assert!(rows("events", second).await > 0);
    for sql in ["DETACH TABLE events SYNC", "ATTACH TABLE events"] {
        ch.query(sql).execute().await.unwrap();
    }
    assert_eq!(prune::finish_running(b.store()).await.unwrap().len(), 1);
    assert_eq!(rows("events", second).await, 0);
    clean(&target).await;
}

// Property: a restore is done only after a good call of the disk: when the disk refuses it, the restore ends with that
// error and keeps its mark, so `migrate` refuses these engines and no role starts on them. Source of truth:
// docs/spec/flow.md#one-sync ("Every other writer"), docs/spec/deploy.md#restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_is_not_done_before_its_call() {
    let a = TempDb::with_views().await;
    let target = target(&a).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let mut b = TempDb::unmigrated().await;
    b.sync_with(|| Err("a test disk that fails".to_owned()));
    let failed = onto(&b, &target, &backup.id).await.unwrap_err();
    assert!(matches!(failed, Error::DiskSync { .. }), "{failed}");
    let refused = restore::whole(b.store()).await.unwrap_err().to_string();
    assert!(refused.contains("stopped here"), "{refused}");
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
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = plan_of(&backup.id, &secrets, &users, &toml);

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
    let stop = async { while rows_of(&c, "relays").await == 0 {} };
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

// Property (docs/spec/deploy.md#backup, "A target that does not answer"): a bucket that loses two requests for one file of
// PostgreSQL, the first with 503 and the second with no answer, ends no restore: it would start again from zero. Source
// of truth: the requests as the way to the bucket saw them, and the rows of A.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_that_loses_a_request_ends_no_restore() {
    let a = TempDb::with_views().await;
    let bucket = target(&a).await;
    super::backup::insert(&a, DEC, 5, 0).await;
    let backup = run(a.store(), &bucket, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let own = OwnCollection::new(&a);
    let twice = [("GET", "/postgres/"), ("GET", "/postgres/")];
    let (through, asked) = own.over_a_bad_way(&a, &twice).await;
    // The plan comes after the write of the collection and before the first `RESTORE`.
    let mut straight = |_: &Plan| {
        let set = own.straight();
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(set));
    };
    let r = plan_of(&backup.id, &secrets, &users, &toml);
    let doc = restore::run_until(b.store(), &through, &r, &mut straight, pending())
        .await
        .unwrap();
    assert!(doc.ok, "{doc:?}");
    let gone = lost(&asked);
    assert!(gone.len() == 2 && gone[0] == gone[1], "{gone:?}");
    let count = "SELECT count() FROM events";
    let count = b.clickhouse().query(count).fetch_one::<u64>().await;
    assert_eq!(count.unwrap(), 5);
    clean(&bucket).await;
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
    let a = TempDb::with_views().await;
    let own = OwnCollection::new(&a);
    let target = own.target(&a, SECRET).await;
    super::backup::insert(&a, DEC, 5, 0).await;
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let r = Restore {
        s3_tries: 4,
        ..plan_of(&backup.id, &secrets, &users, &toml)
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
    let user = User::new(&c, &secrets);
    let users = [user.name.as_str()];
    let r = plan_of(&backup.id, &secrets, &users, &toml);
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

// Property (docs/spec/data.md#write-chain, "never reused"; docs/spec/statistics.md#rank): the number of a ranking run
// after a restore is above every restored one, also when PostgreSQL is of an earlier moment than ClickHouse. While the
// sequence is behind, `doctor` counts it in `identity_sequences_behind_data` and names the repair by its exit code, and
// `reconcile` moves it; a second run moves nothing. An installation that never signed gets the time that its first
// signing comes after. Source of truth: the runs written here and nextval of the sequence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rank_run_goes_on() {
    use bigbrotr_store::pg::rows::rank_run;
    let a = TempDb::with_views().await;
    let target = target(&a).await;
    for n in 1..=3 {
        let number = rank_run::next(a.postgres()).await.unwrap();
        assert_eq!(number, n);
        super::backup::ranking_run(&a, number, n != 2).await;
    }
    let backup = run(a.store(), &target, plan(start())).await.unwrap();
    let b = TempDb::unmigrated().await;
    let doc = onto(&b, &target, &backup.id).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    assert_eq!(rank_run::next(b.postgres()).await.unwrap(), 4);
    let sql = "SELECT count(*), min((checkpoint->>'after')::bigint) FROM job WHERE name = 'nip85'";
    let row = b.postgres().query_one(sql, &[]).await.unwrap();
    assert_eq!(row.get::<_, i64>(0), 1);
    assert!(
        row.get::<_, Option<i64>>(1).is_some(),
        "the time that the first signing comes after"
    );

    let behind = async || {
        let doc = doctor::run_with(b.store(), doctor::Args::waiting(Duration::ZERO))
            .await
            .unwrap();
        let n = doc.invariants.unwrap().identity_sequences_behind_data;
        (n, OpsReport::Doctor(Box::new(doc)).exit_code())
    };
    assert_eq!(behind().await, (0, 0));
    super::backup::ranking_run(&b, 9, true).await;
    assert_eq!(behind().await, (1, 3));
    let moved: Vec<(String, i64, i64)> = reconcile::sequences(b.store())
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.name, m.from, m.to))
        .collect();
    assert_eq!(moved, [("rank".to_owned(), 5, 10)]);
    assert_eq!(behind().await, (0, 0));
    assert_eq!(rank_run::next(b.postgres()).await.unwrap(), 10);
    assert_eq!(reconcile::sequences(b.store()).await.unwrap(), []);
    clean(&target).await;
}

// Property (test `restore::rank_publication_off`): a backup taken with a publication on restores to a
// `bigbrotr.toml.restored` with it off, below a line that names the restore, and every other byte as it was; the
// document and its text name NIP-85 and the table that turns it on again. The file at the target stays as the backup
// took it. That a file with publication off comes back unchanged is `publications_are_off`, and the files of the other
// tests here. Of the own events the NIP-66 ones stay out with their sends, as the relays can hold newer ones
// (`restore::no_send_until_on`), and those of another publication come back with their sends; the position of their
// signing gets the time of the restore as `after` and keeps the rest. Source of truth: the text and the rows written
// here, the clock of the engine, and docs/spec/deploy.md#restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rank_publication_off() {
    let a = seeded().await;
    a.postgres()
        .batch_execute(
            "INSERT INTO own_events (publication, pubkey, addr, id, kind, created_at, event) \
               SELECT p, convert_to(p, 'UTF8'), kind || ':', convert_to(p || kind, 'UTF8'), kind, 1, 'x' \
               FROM (VALUES ('nip66', ARRAY[0, 10002, 10166, 30166]), ('nip85', ARRAY[0, 30382])) AS v(p, kinds), \
                 unnest(kinds) AS kind; \
             INSERT INTO own_event_send (event, relay_url, publication, created_at) \
               SELECT id, 'wss://out.example.com', publication, created_at FROM own_events; \
             INSERT INTO job (name, state, started, ended, checkpoint) VALUES \
               ('nip85', 'done', now(), now(), jsonb_build_object('run', 2, 'after', 4)), \
               ('nip85', 'done', now(), now(), jsonb_build_object('run', 3, 'after', 5))",
        )
        .await
        .unwrap();
    let target = target(&a).await;
    let before = "[rank]\nseeds = [\"npub1x\"]\n[rank.publish]\nenabled = true\nrelays = [\"wss://out.example.com\"]\n";
    let mut taken = plan(start());
    taken.config[0].bytes = before.as_bytes().to_vec();
    let backup = run(a.store(), &target, taken).await.unwrap();

    let b = TempDb::unmigrated().await;
    let (secrets, out) = (
        Folder::new(&format!("{}_secrets", b.name())),
        Folder::new(&format!("{}_out", b.name())),
    );
    let user = User::new(&b, &secrets);
    let users = [user.name.as_str()];
    let toml = out.0.join("bigbrotr.toml.restored");
    let sql = "SELECT ceil(extract(epoch FROM clock_timestamp()))::bigint";
    let started: i64 = a.postgres().query_one(sql, &[]).await.unwrap().get(0);
    let doc = restore_into(&b, &target, &plan_of(&backup.id, &secrets, &users, &toml)).await;
    let after = before.replace(
        "enabled = true\n",
        &format!(
            "# turned off by restore {}: set to true to publish again\nenabled = false\n",
            backup.id
        ),
    );
    assert_eq!(std::fs::read_to_string(&toml).unwrap(), after);
    let sql = "SELECT string_agg(o.publication || ' ' || o.addr, ' ' ORDER BY o.addr) \
           FROM own_events o JOIN own_event_send s ON s.event = o.id";
    let row = b.postgres().query_one(sql, &[]).await.unwrap();
    assert_eq!(row.get::<_, String>(0), "nip85 0: nip85 30382:");
    let sql = "SELECT (checkpoint->>'run')::bigint, (checkpoint->>'after')::bigint FROM job \
               WHERE name = 'nip85' ORDER BY id";
    let rows = b.postgres().query(sql, &[]).await.unwrap();
    let rows: Vec<(i64, i64)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!((rows.len(), rows[0], rows[1].0), (2, (2, 4), 3));
    assert!(rows[1].1 >= started, "{rows:?}");
    let off: Vec<(&str, &str)> = doc
        .publication_off
        .iter()
        .map(|p| (p.name.as_str(), p.table.as_str()))
        .collect();
    assert_eq!(off, [("NIP-85", "[rank.publish]")]);
    let stored = format!("backups/{}/config/bigbrotr.toml", backup.id);
    let stored = target.get(&stored).await.unwrap().unwrap();
    assert_eq!(stored, before.as_bytes());
    clean(&target).await;
}

// Property: a backup made while rows of the alias tests wait for their round gives each of them back once: one that
// waits in PostgreSQL alone, and one that ClickHouse holds too, as a round leaves it that a stop cut before its last step.
// The first round of the census on the new host sends both, and the second is one row. A verdict made there while that
// round is open gets a number above those of the backup, so the round leaves its row, and the next one sends it. Source of
// truth: docs/spec/census.md#alias-journal; the rows of both engines of the new host, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alias_tests_that_wait_come_back_once() {
    use bigbrotr_core::RelayId;
    use bigbrotr_core::url::canonical;
    use bigbrotr_store::alias::{AliasTest, Step, Verdict};
    use bigbrotr_store::writer::{CensusEpoch, Families, Round, RoundRow};

    let test = |path: &str| AliasTest {
        relay: None,
        url: canonical(&format!("wss://back.test/{path}")).unwrap(),
        reference: RelayId(1),
        at_ms: W_MS,
        step: Step::Content,
        catch_all: Some(true),
        doc_norms: [None, None],
        events: [20, 20],
        overlap: 0.25,
        access: [String::new(), String::new()],
        verdict: Verdict::Separate,
    };
    let state = async |db: &TempDb| -> (Vec<String>, i64) {
        let rows = db
            .clickhouse()
            .query("SELECT url FROM alias_tests FINAL ORDER BY url")
            .fetch_all()
            .await
            .unwrap();
        let waiting = db
            .postgres()
            .query_one("SELECT count(*) FROM alias_journal", &[])
            .await
            .unwrap();
        (rows, waiting.get(0))
    };
    let names = |paths: &[&str]| -> Vec<String> {
        let of = paths.iter().map(|p| format!("wss://back.test/{p}"));
        of.collect()
    };

    let a = TempDb::with_views().await;
    let target = target(&a).await;
    let census = a.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    lock.alias_tests(&[test("both")]).await.unwrap();
    let mut epoch = CensusEpoch::new();
    lock.take_tests(&mut epoch).await.unwrap();
    epoch.push_round(
        Round::open(1, 1),
        RoundRow {
            started_ms: W_MS,
            finished_ms: W_MS + 300_000,
            canary_ok: true,
            unknown: false,
            subjects: 1,
            families: Some(Families::V4V6),
            vantage: "u0".to_owned(),
            vantage_asn: None,
            clock_offset_s: None,
        },
    );
    a.revoke_insert_from("census", "rounds").await;
    let cut = a.census_writer().await.commit_census(&mut epoch).await;
    assert!(cut.is_err());
    lock.alias_tests(&[test("waits")]).await.unwrap();
    assert_eq!(state(&a).await, (names(&["both"]), 2));
    let backup = run(a.store(), &target, plan(start())).await.unwrap();

    let b = TempDb::unmigrated().await;
    let doc = onto(&b, &target, &backup.id).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    assert_eq!(state(&b).await, (names(&["both"]), 2));
    let census = b.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut epoch = CensusEpoch::new();
    assert_eq!(lock.take_tests(&mut epoch).await.unwrap(), 2);
    lock.alias_tests(&[test("next")]).await.unwrap();
    let mut writer = b.census_writer().await;
    writer.commit_census(&mut epoch).await.unwrap();
    assert_eq!(state(&b).await, (names(&["both", "waits"]), 1));
    let mut epoch = CensusEpoch::new();
    assert_eq!(lock.take_tests(&mut epoch).await.unwrap(), 1);
    writer.commit_census(&mut epoch).await.unwrap();
    assert_eq!(state(&b).await, (names(&["both", "next", "waits"]), 0));
    clean(&target).await;
}

// Property: a round that ends while the backup runs, after its copy of PostgreSQL and before that of `alias_tests`, leaves
// each test there once after a restore: one that waited in the copy and that ClickHouse holds by then, and one made
// after the copy, which ClickHouse alone has. A verdict after the restore gets a number of its own, and the first round
// sends it. Source of truth: docs/spec/census.md#alias-journal; the rows of both engines of the new host, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alias_tests_of_a_round_during_the_backup() {
    use bigbrotr_core::RelayId;
    use bigbrotr_core::url::canonical;
    use bigbrotr_store::alias::{AliasTest, Step, Verdict};
    use bigbrotr_store::writer::CensusEpoch;

    let test = |path: &str| AliasTest {
        relay: None,
        url: canonical(&format!("wss://during.test/{path}")).unwrap(),
        reference: RelayId(1),
        at_ms: W_MS,
        step: Step::Content,
        catch_all: Some(true),
        doc_norms: [None, None],
        events: [20, 20],
        overlap: 0.25,
        access: [String::new(), String::new()],
        verdict: Verdict::Separate,
    };
    // The rows as a reader sees them, whatever parts ClickHouse merged, and those that wait.
    let state = async |db: &TempDb| -> (Vec<String>, i64) {
        let rows = db
            .clickhouse()
            .query("SELECT DISTINCT path(url) FROM alias_tests ORDER BY 1")
            .fetch_all()
            .await
            .unwrap();
        let waiting = db
            .postgres()
            .query_one("SELECT count(*) FROM alias_journal", &[])
            .await
            .unwrap();
        (rows, waiting.get(0))
    };
    let a = TempDb::with_views().await;
    let target = target(&a).await;
    // `sessions` is the first table of the copy, and `alias_tests` comes after it: each is there by a row.
    a.clickhouse()
        .query("INSERT INTO sessions (id, relay) VALUES (1, 1)")
        .execute()
        .await
        .unwrap();
    let census = a.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    let mut writer = a.census_writer().await;
    let mut round = async || {
        let mut epoch = CensusEpoch::new();
        lock.take_tests(&mut epoch).await.unwrap();
        writer.commit_census(&mut epoch).await.unwrap();
    };
    lock.alias_tests(&[test("before")]).await.unwrap();
    round().await;
    lock.alias_tests(&[test("waits"), test("too")])
        .await
        .unwrap();
    let during = async {
        lock.alias_tests(&[test("during")]).await.unwrap();
        round().await;
        assert_eq!(state(&a).await.1, 0);
    };
    let hooks = Hooks::awaiting(Point::Listed("sessions"), during);
    let backup = run_with(a.store(), &target, plan(start()), hooks)
        .await
        .unwrap();

    let b = TempDb::unmigrated().await;
    let doc = onto(&b, &target, &backup.id).await.unwrap();
    assert!(doc.ok, "{doc:?}");
    let all = ["/before", "/during", "/too", "/waits"].map(str::to_owned);
    assert_eq!(state(&b).await, (all.to_vec(), 2));
    let census = b.store_as("census").await;
    let lock = census.census_lock().await.unwrap();
    lock.alias_tests(&[test("after")]).await.unwrap();
    assert_eq!(state(&b).await.1, 3);
    let mut epoch = CensusEpoch::new();
    lock.take_tests(&mut epoch).await.unwrap();
    b.census_writer()
        .await
        .commit_census(&mut epoch)
        .await
        .unwrap();
    let mut want = all.to_vec();
    want.insert(0, "/after".to_owned());
    assert_eq!(state(&b).await, (want, 0));
    clean(&target).await;
}
