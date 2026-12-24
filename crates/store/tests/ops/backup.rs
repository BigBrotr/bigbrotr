//! `backup run` against the service s3 of compose.yaml and the engines (docs/spec/deploy.md#backup). Each test writes
//! under a folder of its own, named as its database, in one bucket. The named collection `bb_backup` is global to the
//! ClickHouse server, and the tests and gates that run at once share it: every test writes the same test values into it
//! (`KEY`, `SECRET`, the endpoint), and no test puts another content into it. A step that needs another content (a
//! wrong secret, a stale key) writes a collection of its own, `bb_backup_<its database>` (`Target::in_collection`), and
//! drops it at its end (`OwnCollection`). The truths: row counts written here, and partitions restored from the pieces
//! with ClickHouse's own `RESTORE`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::time::{Duration, SystemTime};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::backup::manifest::Manifest;
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::{
    BackupCmd, ConfigFile, Expired, Point, Report, Run, run, run_with,
};
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::ops::{Checked, Facts, Hooks, OpsReport};
use bigbrotr_store::pg::rows::job::{self, State};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};
use bytes::Bytes;
use http_body_util::Full;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde_json::Value;
use tokio::sync::OnceCell;

const BUCKET: &str = "bigbrotr-test";
/// The one key of the test S3 server (compose.yaml, `s3-identities`).
const KEY: &str = "bigbrotr-test";
const SECRET: &str = "bigbrotr-test-secret";

/// 2024-11-01 and 2024-12-01, UTC: two months of `events` and `sightings`.
pub(crate) const NOV: u64 = 1_730_419_200;
pub(crate) const DEC: u64 = 1_733_011_200;

fn endpoint() -> String {
    std::env::var("BB_TEST_S3").unwrap_or_else(|_| "http://127.0.0.1:18333".to_owned())
}

/// The service s3, started once per test process (`docker compose up --no-recreate s3`, unless `BB_TEST_S3` names
/// another server), reachable from ClickHouse, taking object writes under its lock, and the bucket of the tests.
async fn s3_up(db: &TempDb) {
    static UP: OnceCell<()> = OnceCell::const_new();
    UP.get_or_init(|| async {
        if std::env::var("BB_TEST_S3").is_err() {
            compose(&["up", "-d", "--wait", "--no-recreate", "s3"]);
            if !reachable(db).await {
                // s3 runs in the network of clickhouse: after a recreate of clickhouse it keeps the old network, stays
                // healthy, and nothing reaches it. One test process repairs it; the others find it repaired.
                let lock = std::fs::File::create(std::env::temp_dir().join("bigbrotr-test-s3.lock")).unwrap();
                lock.lock().unwrap();
                if !reachable(db).await {
                    compose(&["up", "-d", "--wait", "--no-deps", "--force-recreate", "s3"]);
                }
            }
        }
        assert!(
            reachable(db).await,
            "ClickHouse cannot reach the test S3 at {}; after a recreate of clickhouse: docker compose up -d --wait \
             --no-deps --force-recreate s3 (docs/spec/deploy.md#test-s3)",
            endpoint()
        );
        let bucket = Bucket::new(
            url::Url::parse(&endpoint()).unwrap(),
            UrlStyle::Path,
            BUCKET,
            "us-east-1",
        )
        .unwrap();
        let url = bucket
            .create_bucket(&Credentials::new(KEY, SECRET))
            .sign(Duration::from_secs(600));
        let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
        let request = hyper::Request::put(url.as_str())
            .body(Full::new(Bytes::new()))
            .unwrap();
        let status = client.request(request).await.unwrap().status();
        // 409: the bucket exists, made by an earlier test process.
        assert!(
            status.is_success() || status.as_u16() == 409,
            "create bucket: {status}"
        );
        writes_locked(&bucket, &client).await;
    })
    .await;
}

/// Returns when the S3 server takes an object write under its write lock. SeaweedFS answers its health URL some
/// seconds before its lock ring is up (8 s after a start, measured); until then each object PUT waits for a lock, up
/// to 15 s, and gets `503` if none comes. ClickHouse gives up on such a PUT after 3 s and sends it again while the
/// first one still runs: the two race at the server. On the `.lock` of a `BACKUP` the late one gets `412`, and
/// ClickHouse fails the `BACKUP` with "A concurrent backup writing to the same destination"; a late data file lands
/// after the test removed its folder (#1537, both on 26.8.67.13). A PUT of this client has no timeout, so its `200`
/// means the server granted the lock: from then on the lock ring is up. The marker is outside every test folder.
async fn writes_locked(
    bucket: &Bucket,
    client: &Client<hyper_util::client::legacy::connect::HttpConnector, Full<Bytes>>,
) {
    let credentials = Credentials::new(KEY, SECRET);
    let mut answers = Vec::new();
    for _ in 0..4 {
        let url = bucket
            .put_object(Some(&credentials), "ready")
            .sign(Duration::from_secs(600));
        let request = hyper::Request::put(url.as_str())
            .body(Full::new(Bytes::from_static(b"ready")))
            .unwrap();
        let status = client.request(request).await.unwrap().status();
        if status.is_success() {
            return;
        }
        // 503: no lock server answered yet; the next PUT waits for it again.
        answers.push(status);
    }
    panic!("the test S3 grants no object write lock: {answers:?}");
}

/// `docker compose` on the compose.yaml of this checkout.
fn compose(args: &[&str]) {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compose.yaml");
    let status = std::process::Command::new("docker")
        .args(["compose", "-f", file])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "docker compose {args:?}: {status}");
}

/// ClickHouse reaches the S3 server: the answer of its health URL, read by ClickHouse. The body is read, because
/// `count()` of a `RawBLOB` URL is 1 without a connection (measured on 26.8.59.11).
async fn reachable(db: &TempDb) -> bool {
    db.clickhouse()
        .query(&format!(
            "SELECT length(raw_blob) FROM url('{}/healthz', RawBLOB) \
             SETTINGS http_max_tries = 1, http_connection_timeout = 2, max_execution_time = 10",
            endpoint()
        ))
        .fetch_all::<u64>()
        .await
        .is_ok()
}

/// Deletes the folder of `db` at the target, as `TempDb` drops its database: the test S3 keeps its data in memory.
pub(crate) async fn clean(target: &Target) {
    for folder in ["backups", "pieces"] {
        target.remove(folder).await.unwrap();
    }
    let left: Vec<String> = files(target).await.into_iter().map(|(p, _)| p).collect();
    assert!(left.is_empty(), "left at the target: {left:?}");
}

/// The target of `db`: its own folder in the test bucket.
pub(crate) async fn target(db: &TempDb) -> Target {
    s3_up(db).await;
    Target::parse(&target_url(db), || Ok(credentials())).unwrap()
}

/// `BIGBROTR_BACKUP_URL` of the target of `db`.
pub(crate) fn target_url(db: &TempDb) -> String {
    format!("s3://{BUCKET}/{}?endpoint={}", db.name(), endpoint())
}

/// The text of `secrets/backup_credentials` for the test S3 server.
pub(crate) fn credentials() -> String {
    format!("{KEY} {SECRET}\n")
}

/// The collection of a test of its own, `bb_backup_<its database>`, dropped when the test ends, passed or failed, as
/// `TempDb` drops its database.
struct OwnCollection {
    name: String,
    ch: clickhouse::Client,
}

impl OwnCollection {
    fn new(db: &TempDb) -> OwnCollection {
        OwnCollection {
            name: format!("bb_backup_{}", db.name()),
            ch: db.clickhouse().clone(),
        }
    }

    /// The target of `db` through this collection, with the test key and `secret`.
    async fn target(&self, db: &TempDb, secret: &str) -> Target {
        s3_up(db).await;
        let url = format!("s3://{BUCKET}/{}?endpoint={}", db.name(), endpoint());
        Target::parse(&url, || Ok(format!("{KEY} {secret}\n")))
            .unwrap()
            .in_collection(&self.name)
    }

    /// The key names of the collection, read as hex by ClickHouse and sorted; `None` when there is no collection.
    async fn keys(&self) -> Option<Vec<Vec<u8>>> {
        let keys: Option<Vec<String>> = self
            .ch
            .query("SELECT arrayMap(k -> hex(k), mapKeys(collection)) FROM system.named_collections WHERE name = ?")
            .bind(&self.name)
            .fetch_optional()
            .await
            .unwrap();
        keys.map(|keys| {
            let mut keys: Vec<Vec<u8>> = keys.iter().map(|k| hex::decode(k).unwrap()).collect();
            keys.sort();
            keys
        })
    }

    async fn set(&self, keys: &str) {
        self.ch
            .query(&format!("ALTER NAMED COLLECTION {} SET {keys}", self.name))
            .execute()
            .await
            .unwrap();
    }
}

impl Drop for OwnCollection {
    fn drop(&mut self) {
        let (name, ch) = (self.name.clone(), self.ch.clone());
        // Drop cannot await: the DROP runs on a thread with a runtime of its own.
        let dropped = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(
                    ch.query(&format!("DROP NAMED COLLECTION IF EXISTS {name}"))
                        .execute(),
                )
        })
        .join();
        if !matches!(dropped, Ok(Ok(()))) {
            eprintln!("named collection {}: not dropped", self.name);
        }
    }
}

/// The three keys that the write leaves, sorted.
fn three_keys() -> Vec<Vec<u8>> {
    let mut keys: Vec<Vec<u8>> = ["url", "access_key_id", "secret_access_key"]
        .iter()
        .map(|k| k.as_bytes().to_vec())
        .collect();
    keys.sort();
    keys
}

/// A `BACKUP` of the test's `events` to `target` at a new folder of its own: the result as ClickHouse gives it.
async fn backup_through(
    db: &TempDb,
    target: &Target,
    n: usize,
) -> Result<(), clickhouse::error::Error> {
    db.clickhouse()
        .query(&format!(
            "BACKUP TABLE events TO {}",
            target.clickhouse(&format!("pieces/probe/{n}"))
        ))
        .execute()
        .await
}

/// A start time one hour ahead, so every part written by the test is older than the first backup's minute; each later
/// backup of a test adds one minute.
pub(crate) fn start() -> i64 {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    i64::try_from(now).unwrap() + 3_600
}

pub(crate) fn plan(at: i64) -> Run {
    Run {
        at,
        tag: None,
        config: vec![ConfigFile {
            name: "bigbrotr.toml",
            bytes: b"[collect]\n".to_vec(),
        }],
        lock_wait: Duration::from_secs(5),
        // A guard of 1 byte: the disk of the test engine always has room for a piece read.
        disk_free_min: DiskFreeMin::Bytes(1),
        daily: false,
    }
}

pub(crate) async fn insert(db: &TempDb, month: u64, n: u64, from: u64) {
    insert_into(db, &["events", "sightings"], month, n, from).await;
}

/// `n` rows into each of `tables`, at the seconds `month + from` onward.
async fn insert_into(db: &TempDb, tables: &[&str], month: u64, n: u64, from: u64) {
    for table in tables {
        db.clickhouse()
            .query(&format!(
                "INSERT INTO {table} (created_at) SELECT {month} + {from} + number FROM numbers({n})"
            ))
            .execute()
            .await
            .unwrap();
    }
}

pub(crate) async fn manifest(target: &Target, id: &str) -> Manifest {
    let bytes = target
        .get(&format!("backups/{id}/BACKUP.json"))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub(crate) fn entry<'a>(
    m: &'a Manifest,
    table: &str,
    partition: &str,
) -> &'a bigbrotr_store::ops::backup::manifest::TableEntry {
    m.tables
        .iter()
        .find(|t| t.table == table && t.partition == partition)
        .unwrap()
}

/// The rows of `piece` (one partition of `events`), restored with its chain by ClickHouse into a table of its own.
async fn restored(db: &TempDb, piece: &str, name: &str) -> u64 {
    restored_of(db, "events", piece, name).await
}

/// The rows of `piece` (one partition of `table`), restored with its chain by ClickHouse into the table `name`. The
/// table is made first and its merges are stopped, so no merge of repeat rows runs between the restore and the count.
/// It writes its parts and its metadata file with no fsync, as the piece reads of `backup run` write their parts
/// (docs/spec/deploy.md#backup): the copy is read once and dropped, and with the settings of the record table the
/// restore waited for the disk at each part (#1957).
async fn restored_of(db: &TempDb, table: &str, piece: &str, name: &str) -> u64 {
    let ch = db.clickhouse();
    for query in [
        format!(
            "CREATE TABLE {name} AS {table} SETTINGS fsync_after_insert = 0, fsync_part_directory = 0"
        ),
        format!("SYSTEM STOP MERGES {name}"),
        // The table differs from the one in the piece by the two settings only.
        format!(
            "RESTORE TABLE {table} AS {name} FROM S3(bb_backup, '{}/{piece}') SETTINGS allow_different_table_def = 1",
            db.name()
        ),
    ] {
        ch.query(&query)
            .with_setting("fsync_metadata", "0")
            .execute()
            .await
            .unwrap();
    }
    ch.query(&format!("SELECT count() FROM {name}"))
        .fetch_one()
        .await
        .unwrap()
}

/// Each entry of `m` restores to exactly its `rows`: the piece with its chain, read by ClickHouse's `RESTORE`.
async fn restores_to_its_rows(db: &TempDb, m: &Manifest, tag: &str) {
    for (i, e) in m.tables.iter().enumerate() {
        let held = restored_of(db, &e.table, &e.piece, &format!("r_{tag}{i}")).await;
        assert_eq!(held, e.rows, "{e:?}");
    }
}

async fn rows(db: &TempDb, partition: &str) -> u64 {
    db.clickhouse()
        .query(&format!(
            "SELECT count() FROM events WHERE _partition_id = '{partition}'"
        ))
        .fetch_one()
        .await
        .unwrap()
}

/// The backup id of `at`, by the formula of the command.
pub(crate) async fn id_of(db: &TempDb, at: i64) -> String {
    db.clickhouse()
        .query(&format!(
            "SELECT formatDateTime(toDateTime({at}, 'UTC'), '%Y-%m-%dT%H%iZ', 'UTC')"
        ))
        .fetch_one()
        .await
        .unwrap()
}

/// Every file at the target, by path.
pub(crate) async fn files(target: &Target) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut folders = vec![String::new()];
    while let Some(folder) = folders.pop() {
        let list = if folder.is_empty() {
            let mut top = target.children("backups").await.unwrap();
            top.iter_mut().for_each(|c| *c = format!("backups/{c}"));
            let mut pieces = target.children("pieces").await.unwrap();
            pieces.iter_mut().for_each(|c| *c = format!("pieces/{c}"));
            top.extend(pieces);
            top
        } else {
            target
                .children(&folder)
                .await
                .unwrap()
                .into_iter()
                .map(|c| format!("{folder}/{c}"))
                .collect()
        };
        for path in list {
            match target.get(&path).await.unwrap() {
                Some(bytes) => out.push((path, bytes)),
                None => folders.push(path),
            }
        }
    }
    out
}

// Property: a second backup copies only the changed partition, as an increment on the piece of the newest complete
// manifest, and names the old piece for the others; a partition with `chain_bad`, or whose chain holds 30 pieces,
// gets a new base and the mark goes. Source of truth: the rows inserted here, and ClickHouse's RESTORE of each piece
// with its chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chains_on_manifest() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, NOV, 5, 0).await;
    insert(&db, DEC, 5, 0).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let events = first.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.bases, ["202411", "202412"]);
    let m1 = manifest(&target, &first.id).await;

    insert(&db, DEC, 3, 100).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let events = second.tables.iter().find(|t| t.table == "events").unwrap();
    assert!(events.bases.is_empty(), "{events:?}");
    assert_eq!(events.increments, ["202412"]);
    let m2 = manifest(&target, &second.id).await;
    assert_eq!(
        entry(&m2, "events", "202411"),
        entry(&m1, "events", "202411")
    );
    let dec = entry(&m2, "events", "202412");
    assert_eq!(dec.chain, [entry(&m1, "events", "202412").piece.clone()]);
    assert_eq!(dec.rows, 8);
    assert_eq!(
        restored(&db, &dec.piece, "r_dec").await,
        rows(&db, "202412").await
    );
    assert!(second.pieces_shared >= 1, "{second:?}");

    // A failed proof marked 202411: the next backup copies it whole although it did not change, and clears the mark.
    db.postgres()
        .execute(
            "INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result, chain_bad) \
             VALUES ('events', '202411', $1, $2, 1, now(), 'fail', true)",
            &[&first.id, &entry(&m1, "events", "202411").piece],
        )
        .await
        .unwrap();
    let third = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    let events = third.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.bases, ["202411"]);
    let m3 = manifest(&target, &third.id).await;
    assert!(entry(&m3, "events", "202411").chain.is_empty());
    assert_eq!(
        restored(&db, &entry(&m3, "events", "202411").piece, "r_nov").await,
        5
    );
    let bad: bool = db
        .postgres()
        .query_one(
            "SELECT chain_bad FROM backup_proof WHERE tbl = 'events' AND partition = '202411'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!bad);

    // A chain of 29 under the piece: 30 pieces, so the next change starts a base. The manifest is the truth of the base
    // choice, so the test writes that chain into the newest manifest.
    let mut m3 = m3;
    let at = m3
        .tables
        .iter()
        .position(|t| t.table == "events" && t.partition == "202412")
        .unwrap();
    m3.tables[at].chain = (0..29)
        .map(|i| format!("pieces/events/202412/old{i}"))
        .collect();
    target
        .put(
            &format!("backups/{}/BACKUP.json", m3.id),
            serde_json::to_vec(&m3).unwrap(),
        )
        .await
        .unwrap();
    insert(&db, DEC, 1, 200).await;
    let fourth = run(db.store(), &target, plan(t0 + 180)).await.unwrap();
    let events = fourth.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.bases, ["202412"]);
    assert!(events.increments.is_empty());
    let m4 = manifest(&target, &fourth.id).await;
    assert!(entry(&m4, "events", "202412").chain.is_empty());
    assert_eq!(
        restored(&db, &entry(&m4, "events", "202412").piece, "r_dec2").await,
        9
    );
    clean(&target).await;
}

// Property (race): a BACKUP of a killed run that ClickHouse still writes when the next run starts ends before expiry
// deletes its piece, so expiry removes the whole piece and ClickHouse writes no file after it. Source of truth:
// system.backups, where that BACKUP ends BACKUP_CREATED, and the listing of the target. The BACKUP is slowed by
// max_backup_bandwidth, so it still runs when the next run starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiry_waits_for_a_running_backup() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 1_000, 0).await;
    let t0 = start();
    let killed = id_of(&db, t0).await;
    let name = format!(
        "S3(bb_backup, '{}/pieces/events/202412/{killed}')",
        db.name()
    );
    db.clickhouse()
        .query(&format!(
            "BACKUP TABLE events PARTITION ID '202412' TO {name} SETTINGS max_backup_bandwidth = 20000 ASYNC"
        ))
        .execute()
        .await
        .unwrap();
    let status = "SELECT toString(status) FROM system.backups WHERE name = ?";
    let ch = db.clickhouse();
    let before: String = ch.query(status).bind(&name).fetch_one().await.unwrap();
    assert_eq!(before, "CREATING_BACKUP");
    let next = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let ended: String = ch.query(status).bind(&name).fetch_one().await.unwrap();
    assert_eq!(ended, "BACKUP_CREATED");
    assert_eq!(next.expiry_before.pieces, 1, "{next:?}");
    let left: Vec<String> = files(&target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| p.contains(&format!("/{killed}")))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup, test `backup_after_killed_piece`): a backup killed inside a piece, and killed
// between its pieces and its manifest, leaves no manifest; the next backup chains on the piece of the newest complete
// manifest, never on the newest folder, and passes; expiry deletes the unnamed piece and the folder with no manifest.
// The kill is the state it leaves at the target: a piece of the same BACKUP statement with its `.backup` file removed
// (ClickHouse writes that file last), and a PostgreSQL copy with no BACKUP.json beside it. Source of truth: the rows
// inserted here, the RESTORE of the new piece, and the listing of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_after_killed_piece() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 5, 0).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    let base = entry(&m1, "events", "202412").piece.clone();

    insert(&db, DEC, 4, 100).await;
    let killed = id_of(&db, t0 + 60).await;
    let killed_piece = format!("pieces/events/202412/{killed}");
    db.clickhouse()
        .query(&format!(
            "BACKUP TABLE events PARTITION ID '202412' TO S3(bb_backup, '{0}/{killed_piece}') \
             SETTINGS base_backup = S3(bb_backup, '{0}/{base}')",
            db.name()
        ))
        .execute()
        .await
        .unwrap();
    target
        .delete(&format!("{killed_piece}/.backup"))
        .await
        .unwrap();
    // A piece the killed run ended, which no manifest names: killed between a piece and the manifest.
    db.clickhouse()
        .query(&format!(
            "BACKUP TABLE sightings PARTITION ID '202412' TO S3(bb_backup, '{}/pieces/sightings/202412/{killed}')",
            db.name()
        ))
        .execute()
        .await
        .unwrap();
    target
        .put(
            &format!("backups/{killed}/postgres/job.copy.zst"),
            b"x".to_vec(),
        )
        .await
        .unwrap();

    let next = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    assert_eq!(next.expiry_before.incomplete, 1, "{next:?}");
    assert_eq!(next.expiry_before.pieces, 2, "{next:?}");
    let m = manifest(&target, &next.id).await;
    let dec = entry(&m, "events", "202412");
    assert_eq!(dec.chain, std::slice::from_ref(&base));
    assert_eq!(restored(&db, &dec.piece, "r_next").await, 9);
    // An object store can list an empty folder for a while: the truth is that no file of the two is left.
    let left: Vec<String> = files(&target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| p.contains(&format!("/{killed}/")))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    clean(&target).await;
}

// Property (test `backup::failed_run_keeps_the_newest`, #2162; docs/spec/deploy.md#backup, retention step 1): the
// newest complete backup stays at the target until a newer one is complete. One backup 36 days old with no tag; the
// next run expires first, then a piece of it is refused (its collection gets a wrong secret after the copy of
// `sightings`, so the `BACKUP` of `events` gets 403): the run fails, exit 1, and the old backup is at the target as it
// was, each file byte for byte, and each of its pieces restores to its rows. The run after it passes: its increment of
// the changed month chains on the old piece, and its expiry then removes the old backup, the folder of the failed run
// and its piece, and keeps each piece that the new manifest names, which restores to its rows. Source of truth: the
// rows inserted here, the listing of the target, and ClickHouse's RESTORE of each piece with its chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_run_keeps_the_newest() {
    let db = TempDb::new().await;
    let shared = target(&db).await;
    let own = OwnCollection::new(&db);
    let refused = own.target(&db, SECRET).await;
    insert(&db, DEC, 5, 0).await;
    let t0 = start();
    let old = run(db.store(), &shared, plan(t0)).await.unwrap();
    let m_old = manifest(&shared, &old.id).await;
    let before = files(&shared).await;

    insert(&db, DEC, 3, 100).await;
    let day = 86_400;
    let e = run_with(
        db.store(),
        &refused,
        plan(t0 + 36 * day),
        Hooks::awaiting(
            Point::Counted("events"),
            own.set("secret_access_key = 'wrong'"),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().contains("ACCESS_DENIED"), "{e}");
    let failed = id_of(&db, t0 + 36 * day).await;
    let after: BTreeMap<String, Vec<u8>> = files(&shared).await.into_iter().collect();
    assert!(
        after.keys().any(|p| p.contains(&format!("/{failed}"))),
        "the failed run wrote: {:?}",
        after.keys()
    );
    for (path, bytes) in &before {
        assert!(after.get(path) == Some(bytes), "{path}: gone or changed");
    }
    restores_to_its_rows(&db, &m_old, "old").await;
    // What `status backup` shows of it: the error, with no byte of the secret, and the last complete backup before it.
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let b = c.backup_status(SystemTime::now()).await.unwrap();
    assert_eq!(b.last_ok.unwrap().1, Some(old.id.clone()));
    let [last] = &b.runs[..] else {
        panic!("one command ran: {:?}", b.runs)
    };
    assert_eq!(
        (last.state, last.id.as_deref()),
        (State::Failed, Some(&*failed))
    );
    let error = last.error.as_deref().unwrap();
    assert!(error.contains("ACCESS_DENIED"), "{error}");
    assert!(
        !error.contains("wrong") && !error.contains(SECRET),
        "{error}"
    );

    let next = run(db.store(), &shared, plan(t0 + 36 * day + 60))
        .await
        .unwrap();
    assert_eq!(next.expiry_before.backups, 0, "{next:?}");
    assert_eq!(next.expiry_before.incomplete, 1, "{next:?}");
    assert_eq!(next.expiry_after.backups, 1, "{next:?}");
    let m = manifest(&shared, &next.id).await;
    let base = &entry(&m_old, "events", "202412").piece;
    assert_eq!(
        &entry(&m, "events", "202412").chain,
        std::slice::from_ref(base)
    );
    let left: Vec<String> = files(&shared)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| {
            p.starts_with(&format!("backups/{}/", old.id)) || p.contains(&format!("/{failed}"))
        })
        .collect();
    assert!(left.is_empty(), "{left:?}");
    restores_to_its_rows(&db, &m, "new").await;
    clean(&shared).await;
}

// Property (test `backup_lock_single_writer`): while another process holds the job lock `backup`, `backup run` waits,
// then exits 1, names the holder from its running job row and writes nothing; when the lock ends within the wait, the
// waiting run takes it and completes, and the job row of the dead holder ends as failed. Source of truth: the lock and
// the row that the test holds, and pg_locks, where the waiting run is an advisory lock not granted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_lock_single_writer() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let pg = db.postgres();
    pg.execute("SELECT pg_advisory_lock(hashtext('backup'))", &[])
        .await
        .unwrap();
    pg.execute(
        "INSERT INTO job (name, args, state, started) VALUES \
         ('backup', '{\"by\": \"backup run\", \"daily\": true, \"id\": \"2026-01-02T0304Z\"}', 'running', now())",
        &[],
    )
    .await
    .unwrap();
    let t0 = start();
    let mut short = plan(t0);
    short.lock_wait = Duration::from_secs(1);
    let e = run(db.store(), &target, short).await.unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let text = e.to_string();
    assert!(
        text.contains(
            "busy: maintain holds the job lock backup (daily backup 2026-01-02T0304Z, started"
        ) && text.contains("waited 1 s; nothing was written"),
        "{text}"
    );
    assert!(target.children("backups").await.unwrap().is_empty());

    let mut long = plan(t0);
    long.lock_wait = Duration::from_secs(120);
    let waiting = run(db.store(), &target, long);
    let release = async {
        let not_granted = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
                           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
        while pg
            .query_one(not_granted, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 0
        {}
        pg.execute("SELECT pg_advisory_unlock(hashtext('backup'))", &[])
            .await
            .unwrap();
    };
    let (done, ()) = tokio::join!(waiting, release);
    let done = done.unwrap();
    manifest(&target, &done.id).await;
    let states: Vec<String> = pg
        .query(
            "SELECT state FROM job WHERE name = 'backup' ORDER BY id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    // The dead holder's row, the refused run's row (it never took the lock: no row), the run that waited.
    assert_eq!(states, ["failed", "done"]);
    clean(&target).await;
}

// Property (test `backup::refuses_same_file_system`): a file:// target whose disk `backups` is on the file system of
// the ClickHouse data exits 2 with "this is not a backup", before the lock and before any write, also while inserts
// change the free bytes between the reads of the two disks; `status backup` reads the same text. Source of truth: the test ClickHouse of compose.yaml,
// whose disk `backups` is a folder of its data volume.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refuses_same_file_system() {
    let db = TempDb::new().await;
    let target = Target::parse("file:///mnt/usb/bigbrotr-backups", || unreachable!()).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let writes = async {
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            insert(&db, DEC, 100, 0).await;
        }
    };
    let refusals = async {
        let mut out = Vec::new();
        for _ in 0..20 {
            out.push(run(db.store(), &target, plan(start())).await.unwrap_err());
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        out
    };
    let ((), refusals) = tokio::join!(writes, refusals);
    for e in &refusals {
        assert_eq!(e.exit_code(), 2, "{e}");
        assert!(e.to_string().starts_with("this is not a backup"), "{e}");
    }
    assert_eq!(backup_jobs(&db).await, 0);
    assert_eq!(last_error(&db).await, refusals.last().map(Error::to_string));
}

// Property (`backup_has_no_keys`, docs/spec/security.md#secrets): no file at the target holds a byte of the S3 secret or
// of a line of the block of .env that config env writes, the PostgreSQL copies decompressed included; the copy of .env
// holds the operator's line. Source of truth: every file at the target, read back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_has_no_keys() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let block_marker = "MARKER-IN-THE-GENERATED-BLOCK";
    let env = format!(
        "BIGBROTR_DATA=./data\n# >>> bigbrotr config env · generated\nX={block_marker}\n# <<< bigbrotr config env\n"
    );
    let mut p = plan(start());
    p.config.push(ConfigFile {
        name: "env",
        bytes: bigbrotr_store::ops::backup::env_lines(&env).into_bytes(),
    });
    let doc = run(db.store(), &target, p).await.unwrap();
    let all = files(&target).await;
    assert!(all.iter().any(|(p, _)| p.ends_with("/BACKUP.json")));
    assert!(all.iter().any(|(p, _)| p.ends_with("/config/env")));
    for (path, bytes) in &all {
        let mut plain = bytes.clone();
        if path.ends_with(".zst") {
            plain.clear();
            zstd::Decoder::new(bytes.as_slice())
                .unwrap()
                .read_to_end(&mut plain)
                .unwrap();
        }
        let text = String::from_utf8_lossy(&plain);
        assert!(!text.contains(SECRET), "{path} holds the S3 secret");
        assert!(
            !text.contains(block_marker),
            "{path} holds a line of the generated block"
        );
        if path.ends_with("/config/env") {
            assert_eq!(text, "BIGBROTR_DATA=./data\n");
        }
    }
    assert!(!serde_json::to_string(&doc).unwrap().contains(SECRET));
    clean(&target).await;
}

// Property (`s3_credentials_not_in_query_log`, docs/spec/security.md#secrets): after a backup to S3, no query in
// `system.query_log` and no line of the server log (`system.text_log`, every level) since the test started holds the
// secret, and `system.named_collections` shows it hidden. The checks read the logs once they hold the two statements
// that carry the secret, the `CREATE` and the `ALTER` of `bb_backup`: ClickHouse adds the row of a statement after its
// answer, so a missing row would pass unseen (#1935). Source of truth: the logs of the ClickHouse server, read as
// admin. Each check compares hex with hex: a literal secret in a check would be folded into a log line of the server
// ("Query condition cache ... position(query, _CAST('<secret>' ...))", measured), so the check would make the leak.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s3_credentials_not_in_query_log() {
    let db = TempDb::new().await;
    let ch = db.clickhouse();
    let since: u32 = ch
        .query("SELECT toUnixTimestamp(now())")
        .fetch_one()
        .await
        .unwrap();
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    run(db.store(), &target, plan(start())).await.unwrap();
    let writes: Vec<String> = db
        .query_log(
            "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND (startsWith(query, 'CREATE NAMED COLLECTION IF NOT EXISTS bb_backup ') \
               OR startsWith(query, 'ALTER NAMED COLLECTION bb_backup SET '))",
            2,
        )
        .await;
    assert_eq!(writes.len(), 2, "the writes of the collection");
    let hex = hex::encode_upper(SECRET);
    for (log, column) in [
        ("query_log", "query"),
        ("query_log", "exception"),
        ("text_log", "message"),
    ] {
        let leaks: u64 = ch
            .query(&format!(
                "SELECT count() FROM system.{log} WHERE event_time >= toDateTime({since}) \
                 AND position(hex({column}), '{hex}') > 0"
            ))
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(leaks, 0, "system.{log}.{column} holds the secret");
    }
    let shown: String = ch
        .query("SELECT toString(collection) FROM system.named_collections WHERE name = 'bb_backup'")
        .fetch_one()
        .await
        .unwrap();
    assert!(
        shown.contains("[HIDDEN]") && !shown.contains(SECRET),
        "{shown}"
    );
    clean(&target).await;
}

// Property (hostile): a manifest that names a piece the target lost makes that partition a new base, so the backup
// passes; a BACKUP.json that is not a manifest stops the run before any write or delete. Source of truth: the rows
// inserted here, RESTORE, and the listing of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn damaged_target() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 3, 0).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let lost = entry(&manifest(&target, &first.id).await, "events", "202412")
        .piece
        .clone();
    target.remove(&lost).await.unwrap();
    insert(&db, DEC, 2, 100).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let events = second.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.bases, ["202412"], "{second:?}");
    let m2 = manifest(&target, &second.id).await;
    assert!(entry(&m2, "events", "202412").chain.is_empty());
    assert_eq!(
        restored(&db, &entry(&m2, "events", "202412").piece, "r_new").await,
        5
    );

    let truncated = id_of(&db, t0 + 90).await;
    target
        .put(
            &format!("backups/{truncated}/BACKUP.json"),
            b"{\"format\":\"bigbrotr.back".to_vec(),
        )
        .await
        .unwrap();
    let before: BTreeSet<String> = files(&target).await.into_iter().map(|(p, _)| p).collect();
    let e = run(db.store(), &target, plan(t0 + 120)).await.unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(
        e.to_string()
            .contains("is not a bigbrotr.backup/1 manifest"),
        "{e}"
    );
    let after: BTreeSet<String> = files(&target).await.into_iter().map(|(p, _)| p).collect();
    assert_eq!(before, after);
    clean(&target).await;
}

// Property (restricted): the SQL users of the roles cannot back up: `collect` and `census` get ACCESS_DENIED from
// ClickHouse at the named collection, before any write at the target. Source of truth: the grants that migrate gives,
// read by the engine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_users_cannot_back_up() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    for user in ["collect", "census"] {
        let store = db.store_as(user).await;
        let e = run(&store, &target, plan(start())).await.unwrap_err();
        assert!(
            matches!(&e, Error::ClickHouse { source, .. } if source.to_string().contains("ACCESS_DENIED")),
            "{user}: {e}"
        );
        assert!(
            target.children("backups").await.unwrap().is_empty(),
            "{user}"
        );
        assert!(
            target.children("pieces").await.unwrap().is_empty(),
            "{user}"
        );
    }
    clean(&target).await;
}

// Property (restricted): a target folder that this process cannot write ends the run with exit 1 and names the file,
// never a credential. Source of truth: a folder of mode 0500 made here, in the scratch folder of cargo.
#[tokio::test]
async fn unwritable_folder_fails() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("bb-backup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut perms = std::fs::metadata(&dir).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o500);
    std::fs::set_permissions(&dir, perms).unwrap();
    let target = Target::File {
        root: dir.clone(),
        url: "file:///mnt/usb/backups".to_owned(),
    };
    let e = target
        .put("backups/x/BACKUP.json", b"{}".to_vec())
        .await
        .unwrap_err();
    let mut perms = std::fs::metadata(&dir).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o700);
    std::fs::set_permissions(&dir, perms).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(e.to_string().contains("write backups/x/BACKUP.json"), "{e}");
}

// Property (docs/spec/deploy.md#backup, the write of the named collection): after the product's write the collection
// has exactly the keys url, access_key_id and secret_access_key, with the values of the secret file; two writers at once
// both succeed; the next BACKUP uses the values with no restart; a collection that no ALTER repairs makes the write
// fail, loudly, after its second try; and `backup run` makes this write for `bb_backup`. Sources of truth: the key names
// of system.named_collections read as hex, the test S3 (it refuses a wrong secret with 403), and system.query_log. Steps
// a to f work on a collection of their own; g writes only the test values into `bb_backup`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collection_follows_the_secret_file() {
    let db = TempDb::new().await;
    insert(&db, DEC, 3, 0).await;
    let own = OwnCollection::new(&db);
    let right = own.target(&db, SECRET).await;
    let ch = db.clickhouse();

    // a. No collection yet: the write creates it, with the three keys, and a BACKUP through it passes.
    assert_eq!(own.keys().await, None);
    right.write_collection(ch).await.unwrap();
    assert_eq!(own.keys().await, Some(three_keys()));
    backup_through(&db, &right, 0).await.unwrap();

    // b. Stale keys, one of them not UTF-8, and `a.b` beside `a`, which ClickHouse deletes only before `a`: the write
    // deletes them.
    own.set(r"region = 'x', `my-key` = 'y', `\xFF` = 'z', `a` = '1', `a.b` = '2'")
        .await;
    assert_eq!(own.keys().await.unwrap().len(), 8);
    right.write_collection(ch).await.unwrap();
    assert_eq!(own.keys().await, Some(three_keys()));

    // c. Two writers at once, each deleting the same stale key: the one that loses reads the keys again and passes.
    for round in 0..20 {
        own.set("region = 'x'").await;
        let (one, two) = tokio::join!(right.write_collection(ch), right.write_collection(ch));
        one.unwrap();
        two.unwrap();
        assert_eq!(own.keys().await, Some(three_keys()), "round {round}");
    }

    // d. A wrong secret: ClickHouse takes it, and the next BACKUP gets 403 from the target. Code 499 (S3_ERROR) with
    // the type ACCESS_DENIED, never `(ACCESS_DENIED)`, code 497, a missing grant. The binary's own client is refused
    // too: there a `backup run` with this secret ends, exit 1.
    let wrong = own.target(&db, "wrong-secret").await;
    wrong.write_collection(ch).await.unwrap();
    let e = backup_through(&db, &wrong, 1)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("S3_ERROR") && e.contains("ACCESS_DENIED") && !e.contains("(ACCESS_DENIED)"),
        "{e}"
    );
    let e = wrong.children("backups").await.unwrap_err();
    assert!(matches!(e, Error::BackupFailed { .. }), "{e}");
    assert_eq!(e.exit_code(), 1);

    // e. The right secret again: the next BACKUP uses it, with no restart.
    right.write_collection(ch).await.unwrap();
    backup_through(&db, &right, 2).await.unwrap();

    // f. A key that no ALTER removes: `url[0]` beside `url`. The write fails after its second try, exit 1, and names
    // the DROP that repairs it.
    let since: String = ch
        .query("SELECT toString(now64(6))")
        .fetch_one()
        .await
        .unwrap();
    own.set("`url[0]` = 'x'").await;
    let e = right.write_collection(ch).await.unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let Error::BackupFailed { detail, fix } = &e else {
        panic!("{e}")
    };
    assert!(detail.contains("(BAD_ARGUMENTS)"), "{detail}");
    assert!(
        fix.contains(&format!("DROP NAMED COLLECTION {}", own.name)),
        "{fix}"
    );
    let tries = logged(ch, 2, || {
        ch.query(
            "SELECT count() FROM system.query_log WHERE event_time_microseconds >= toDateTime64(?, 6) \
             AND exception_code = 36 AND startsWith(query, ?)",
        )
        .bind(&since)
        .bind(format!("ALTER NAMED COLLECTION {} SET", own.name))
    })
    .await;
    assert_eq!(tries, 2, "the ALTER runs twice");
    ch.query(&format!("DROP NAMED COLLECTION {}", own.name))
        .execute()
        .await
        .unwrap();

    // g. `backup run` writes `bb_backup`, with the test values: its ALTER is in the query log of the test database.
    let shared = target(&db).await;
    run(db.store(), &shared, plan(start())).await.unwrap();
    let writes = logged(ch, 1, || {
        ch.query(
            "SELECT count() FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
             AND startsWith(query, 'ALTER NAMED COLLECTION bb_backup SET')",
        )
        .bind(db.name())
    })
    .await;
    assert_eq!(writes, 1);
    clean(&shared).await;
}

/// The count that `query` reads from `system.query_log`, which waits for `n`. ClickHouse sends the answer of a query
/// before it adds the row of that query to the query log (`finishExecutedQuery`: the answer, then `onFinish`), so a
/// `SYSTEM FLUSH LOGS` just after the answer can come before that row (#1602): the read is made again until it counts
/// `n`, at most 100 times; then the caller's assertion shows the count as it is.
async fn logged(
    ch: &clickhouse::Client,
    n: u64,
    query: impl Fn() -> clickhouse::query::Query,
) -> u64 {
    let mut count = 0;
    for _ in 0..100 {
        ch.query("SYSTEM FLUSH LOGS").execute().await.unwrap();
        count = query().fetch_one().await.unwrap();
        if count >= n {
            break;
        }
    }
    count
}

// Property (docs/spec/deploy.md#backup: the collection stays in place at every instant): a write of the collection never
// takes it away from a BACKUP that runs at the same time, and no BACKUP holds a write back. Source of truth: the result
// of each BACKUP, as ClickHouse gives it, and `system.processes` of ClickHouse.
// a. 20 BACKUPs at once beside writes back to back: with DROP then CREATE, 40 to 45 % of such BACKUPs failed
//    (measured), so 20 catch that form.
// b. One BACKUP held long by ClickHouse itself (1 MB at `max_backup_bandwidth` 250 KB/s, 3.7 s measured; on 2 cores a
//    short BACKUP can end before a write does): a write that starts after it is in `system.processes` and ends while it
//    is still there ran inside it. A write that waits for the BACKUPs to end never finds it still there. One writer at a
//    time in a and b, so a DROP then CREATE form meets only the BACKUPs, never a second writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn collection_write_under_backup() {
    let db = TempDb::new().await;
    insert(&db, DEC, 3, 0).await;
    let own = OwnCollection::new(&db);
    let target = own.target(&db, SECRET).await;
    let ch = db.clickhouse();
    target.write_collection(ch).await.unwrap();

    // a.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let writes = async {
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            target.write_collection(ch).await.unwrap();
        }
    };
    let backups = async {
        let results =
            futures_util::future::join_all((0..20).map(|n| backup_through(&db, &target, n))).await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        results
    };
    let ((), results) = tokio::join!(writes, backups);
    let failed: Vec<String> = results
        .into_iter()
        .filter_map(|r| r.err().map(|e| e.to_string()))
        .collect();
    assert!(
        failed.is_empty(),
        "{} of 20 failed: {failed:?}",
        failed.len()
    );

    // b.
    ch.query("CREATE TABLE slow (x String) ENGINE = MergeTree ORDER BY tuple()")
        .execute()
        .await
        .unwrap();
    ch.query("INSERT INTO slow SELECT randomString(1000) FROM numbers(1000)")
        .execute()
        .await
        .unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let slow = async {
        let result = ch
            .query(&format!(
                "BACKUP TABLE slow TO {} SETTINGS max_backup_bandwidth = 250000",
                target.clickhouse("pieces/probe/slow")
            ))
            .execute()
            .await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        result
    };
    let probe = async {
        let mut inside = false;
        while !inside && !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let backup: Option<String> = ch
                .query(
                    "SELECT query_id FROM system.processes WHERE current_database = ? \
                     AND startsWith(query, 'BACKUP TABLE slow')",
                )
                .bind(db.name())
                .fetch_optional()
                .await
                .unwrap();
            let Some(backup) = backup else {
                tokio::task::yield_now().await;
                continue;
            };
            target.write_collection(ch).await.unwrap();
            let still: u64 = ch
                .query("SELECT count() FROM system.processes WHERE query_id = ?")
                .bind(&backup)
                .fetch_one()
                .await
                .unwrap();
            inside = still == 1;
        }
        inside
    };
    let (slow, inside) = tokio::join!(slow, probe);
    slow.unwrap();
    assert!(inside, "no write ran inside the long BACKUP");
    clean(&target).await;
}

/// The entries of `m` in a partition that `prune --before 2025-01` drops (`super::prune::M`).
fn pruned_entries(m: &Manifest) -> Vec<(&str, &str)> {
    m.tables
        .iter()
        .filter(|t| ["events", "sightings", "samples"].contains(&t.table.as_str()))
        .filter(|t| ["202411", "202412"].contains(&t.partition.as_str()))
        .map(|t| (t.table.as_str(), t.partition.as_str()))
        .collect()
}

/// Every file at the target under the pieces of the dropped partitions of `events`, `sightings` and `samples`.
async fn pruned_pieces(target: &Target) -> Vec<String> {
    files(target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| {
            ["events", "sightings", "samples"].iter().any(|t| {
                ["202411", "202412"]
                    .iter()
                    .any(|m| p.starts_with(&format!("pieces/{t}/{m}/")))
            })
        })
        .collect()
}

/// The state and step of the one `prune_log` row in `piece`, restored with its chain into a table of its own: the
/// `removed` marker as a restore gives it.
async fn restored_marker(db: &TempDb, piece: &str, name: &str) -> Vec<(String, u8)> {
    let ch = db.clickhouse();
    ch.query(&format!(
        "RESTORE TABLE prune_log AS {name} FROM S3(bb_backup, '{}/{piece}')",
        db.name()
    ))
    .execute()
    .await
    .unwrap();
    ch.query(&format!(
        "SELECT toString(state), step FROM {name} FINAL ORDER BY id"
    ))
    .fetch_all()
    .await
    .unwrap()
}

// Property (docs/spec/deploy.md#backup: "A partition that `prune` or `keep` dropped has no active part, so it leaves
// the next manifest, and its pieces expire with the last kept manifest that names them"): after `prune --before`, the
// next backup names no dropped partition, keeps the unchanged ones on their old piece and holds the `removed` marker
// (`prune_log`); the backup from before the prune still restores its month while it is kept; 36 days later no file of
// a dropped partition is left. Race: a run killed between a piece and its manifest left a piece of a month that the
// prune then dropped; expiry removes it. Source of truth: the record of `prune::setup` (5 events at second 1,000 of
// 2024-11), the partitions that `prune --before 2025-01` drops, and the listing of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pruned_partition_leaves_the_manifest() {
    let (db, _, _) = super::prune::setup().await;
    let target = target(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    assert_eq!(pruned_entries(&m1).len(), 6, "{m1:?}");
    let nov = entry(&m1, "events", "202411").piece.clone();

    let killed = id_of(&db, t0 + 60).await;
    db.clickhouse()
        .query(&format!(
            "BACKUP TABLE events PARTITION ID '202411' TO S3(bb_backup, '{}/pieces/events/202411/{killed}')",
            db.name()
        ))
        .execute()
        .await
        .unwrap();
    target
        .put(
            &format!("backups/{killed}/postgres/job.copy.zst"),
            b"x".to_vec(),
        )
        .await
        .unwrap();

    super::prune::prune_m(db.store()).await.unwrap();
    let second = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    assert_eq!(
        (second.expiry_before.incomplete, second.expiry_before.pieces),
        (1, 1),
        "{second:?}"
    );
    let m2 = manifest(&target, &second.id).await;
    assert!(pruned_entries(&m2).is_empty(), "{m2:?}");
    assert_eq!(
        entry(&m2, "events", "202501"),
        entry(&m1, "events", "202501")
    );
    assert_eq!(
        restored_marker(&db, &entry(&m2, "prune_log", "all").piece, "r_log").await,
        [("done".to_owned(), 3)]
    );
    // The first backup is in the kept set, so its piece of the dropped month is still there and restores.
    assert_eq!(restored(&db, &nov, "r_nov").await, 5);

    let third = run(db.store(), &target, plan(t0 + 36 * 86_400))
        .await
        .unwrap();
    // The first goes before the run; the second, the newest complete one, only once the third is complete (#2162).
    assert_eq!(
        (third.expiry_before.backups, third.expiry_after.backups),
        (1, 1),
        "{third:?}"
    );
    let m3 = manifest(&target, &third.id).await;
    assert!(pruned_entries(&m3).is_empty(), "{m3:?}");
    assert_eq!(pruned_pieces(&target).await, Vec::<String>::new());
    clean(&target).await;
}

// Property (race, hostile): a backup and a prune are not one writer: each has its own lock, so a backup can run
// between the steps of a prune and at the same time as one, and partitions go while it copies. A backup between step
// 2 and step 3 passes and names what is active then: the events of the months, no sightings of them, and the
// `running` row of `prune_log`. A backup started together with a prune and with an insert into a kept month passes
// too, and each piece of `events` that its manifest names holds its `rows`, the month of the insert too.
// After each prune ends, the next backup names no dropped partition and every piece of `events` it names restores
// to its `rows`. Source of truth: the steps of docs/spec/data.md#prune-restart (step 2 drops `sightings`,
// step 3 `events`), the record of `prune::setup`, and ClickHouse's RESTORE of each piece with its chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backup_while_a_prune_runs() {
    use super::prune::{M, month, prune_m, setup};
    use bigbrotr_store::ops::Hooks;
    use bigbrotr_store::ops::prune::{History, before_with};

    let (db, _, _) = setup().await;
    let target = target(&db).await;
    let other = super::another_store(&db).await;
    let t0 = start();
    let mut between = None;
    before_with(
        db.store(),
        month(M),
        History::LiveOnly,
        Hooks::awaiting(2, async {
            between = Some(run(&other, &target, plan(t0)).await.unwrap());
        }),
    )
    .await
    .unwrap();
    let m1 = manifest(&target, &between.unwrap().id).await;
    assert_eq!(
        pruned_entries(&m1),
        [("events", "202411"), ("events", "202412")]
    );
    assert_eq!(entry(&m1, "events", "202411").rows, 5);
    assert_eq!(
        restored_marker(&db, &entry(&m1, "prune_log", "all").piece, "r_log").await,
        [("running".to_owned(), 2)]
    );
    let after = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let m2 = manifest(&target, &after.id).await;
    assert!(pruned_entries(&m2).is_empty(), "{m2:?}");
    for (i, e) in m2.tables.iter().filter(|t| t.table == "events").enumerate() {
        assert_eq!(restored(&db, &e.piece, &format!("r_a{i}")).await, e.rows);
    }
    clean(&target).await;

    let (twin, _, _) = setup().await;
    let target = self::target(&twin).await;
    let (a, b) = (
        super::another_store(&twin).await,
        super::another_store(&twin).await,
    );
    run(twin.store(), &target, plan(t0)).await.unwrap();
    let feb = month("2025-02").start_s();
    let (pruned, copied, ()) = tokio::join!(
        prune_m(&a),
        run(&b, &target, plan(t0 + 60)),
        insert(&twin, feb, 7, 5_000)
    );
    pruned.unwrap();
    let beside = manifest(&target, &copied.unwrap().id).await;
    let events = beside.tables.iter().filter(|t| t.table == "events");
    for (i, e) in events.enumerate() {
        let held = restored(&twin, &e.piece, &format!("r_c{i}")).await;
        assert_eq!(held, e.rows, "{e:?}");
    }
    let last = run(twin.store(), &target, plan(t0 + 120)).await.unwrap();
    let m = manifest(&target, &last.id).await;
    assert!(pruned_entries(&m).is_empty(), "{m:?}");
    assert_eq!(
        entry(&m, "events", "202502").rows,
        rows(&twin, "202502").await
    );
    for (i, e) in m.tables.iter().filter(|t| t.table == "events").enumerate() {
        assert_eq!(restored(&twin, &e.piece, &format!("r_b{i}")).await, e.rows);
    }
    clean(&target).await;
}

/// 2025-01-01 and 2025-02-01, UTC.
const JAN: u64 = 1_735_689_600;
const FEB: u64 = 1_738_368_000;

async fn drop_events(db: &TempDb, partition: &str) {
    db.clickhouse()
        .query(&format!(
            "ALTER TABLE events DROP PARTITION ID '{partition}'"
        ))
        .execute()
        .await
        .unwrap();
}

async fn chain_bad(db: &TempDb, partition: &str) -> bool {
    db.postgres()
        .query_one(
            "SELECT chain_bad FROM backup_proof WHERE tbl = 'events' AND partition = $1",
            &[&partition],
        )
        .await
        .unwrap()
        .get(0)
}

// Property (docs/spec/deploy.md#backup: the manifest names "every partition that exists at backup time ... the piece
// that holds its data"; race, hostile, restricted): a partition dropped after the `count()` of its table and before
// its `BACKUP` leaves the manifest of that run, whatever the run chose for it: an increment (202411), the same piece
// (202412, which also gets a row again after the drop), a new base for a bad chain (202501, whose mark ends). The
// pieces the run wrote for them go in its own expiry, the partition that stayed (202502) restores to its `rows`,
// and the next run names 202412 and 202501 with the one row that each got after the drop, as a new base: the bad
// chain of 202501 does not grow, although its mark ended. A drop by `collect` at that point is refused and changes
// nothing. Source of truth: the rows inserted and the partitions dropped here, at a point of the run that the test
// holds (no clock), and ClickHouse's RESTORE of each piece with its chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partition_dropped_under_the_run() {
    use bigbrotr_store::ops::Hooks;
    use bigbrotr_store::ops::backup::{Point, run_with};

    let db = TempDb::new().await;
    let target = target(&db).await;
    for month in [NOV, DEC, JAN, FEB] {
        insert(&db, month, 5, 0).await;
    }
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    insert(&db, NOV, 3, 100).await;
    insert(&db, FEB, 2, 100).await;
    db.postgres()
        .execute(
            "INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result, chain_bad) \
             VALUES ('events', '202501', $1, $2, 1, now(), 'fail', true)",
            &[&first.id, &entry(&m1, "events", "202501").piece],
        )
        .await
        .unwrap();

    let other = super::another_store(&db).await;
    let at = Point::Counted("events");
    let second = run_with(
        &other,
        &target,
        plan(t0 + 60),
        Hooks::awaiting(at, async {
            let refused = db
                .clickhouse_as("collect")
                .query("ALTER TABLE events DROP PARTITION ID '202502'")
                .execute()
                .await
                .unwrap_err()
                .to_string();
            assert!(refused.contains("ACCESS_DENIED"), "{refused}");
            for partition in ["202411", "202412", "202501"] {
                drop_events(&db, partition).await;
            }
            insert(&db, DEC, 1, 200).await;
        }),
    )
    .await
    .unwrap();
    let m2 = manifest(&target, &second.id).await;
    let named: Vec<&str> = m2
        .tables
        .iter()
        .filter(|t| t.table == "events")
        .map(|t| t.partition.as_str())
        .collect();
    assert_eq!(named, ["202502"], "{m2:?}");
    let feb = entry(&m2, "events", "202502");
    assert_eq!(feb.rows, 7);
    assert_eq!(restored(&db, &feb.piece, "r_feb").await, 7);
    let events = second.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(
        (
            events.partitions,
            events.bases.len(),
            events.increments.as_slice()
        ),
        (1, 0, ["202502".to_owned()].as_slice()),
        "{events:?}"
    );
    // The increment of 202411 and the base of 202501: written by this run, named by no manifest.
    assert_eq!(second.expiry_after.pieces, 2, "{second:?}");
    assert!(!chain_bad(&db, "202501").await);
    // `sightings` lost no partition: its four months stay named.
    assert_eq!(
        m2.tables.iter().filter(|t| t.table == "sightings").count(),
        4
    );

    insert(&db, JAN, 1, 200).await;
    let third = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    let m3 = manifest(&target, &third.id).await;
    let named: Vec<(&str, u64)> = m3
        .tables
        .iter()
        .filter(|t| t.table == "events")
        .map(|t| (t.partition.as_str(), t.rows))
        .collect();
    assert_eq!(
        named,
        [("202412", 1), ("202501", 1), ("202502", 7)],
        "{m3:?}"
    );
    for partition in ["202412", "202501"] {
        let back = entry(&m3, "events", partition);
        assert!(back.chain.is_empty(), "{back:?}");
        let rows = restored(&db, &back.piece, &format!("r_{partition}")).await;
        assert_eq!(rows, 1, "{partition}");
    }
    clean(&target).await;
}

// Property (race): a partition dropped after the second read of the partitions stays in the manifest of that run, and
// the manifest is true: its piece was copied before the drop and restores to its `rows`. The next run does not name
// it. Source of truth: the 8 rows inserted here, the drop at a point of the run that the test holds, and
// ClickHouse's RESTORE of the piece with its chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partition_dropped_after_the_second_read() {
    use bigbrotr_store::ops::Hooks;
    use bigbrotr_store::ops::backup::{Point, run_with};

    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, NOV, 5, 0).await;
    insert(&db, DEC, 5, 0).await;
    let t0 = start();
    run(db.store(), &target, plan(t0)).await.unwrap();
    insert(&db, NOV, 3, 100).await;

    let other = super::another_store(&db).await;
    let second = run_with(
        &other,
        &target,
        plan(t0 + 60),
        Hooks::awaiting(Point::Checked, async {
            drop_events(&db, "202411").await;
            drop_events(&db, "202412").await;
        }),
    )
    .await
    .unwrap();
    assert_eq!(rows(&db, "202411").await + rows(&db, "202412").await, 0);
    let m2 = manifest(&target, &second.id).await;
    let nov = entry(&m2, "events", "202411");
    assert_eq!((nov.rows, nov.chain.len()), (8, 1), "{nov:?}");
    assert_eq!(restored(&db, &nov.piece, "r_nov").await, 8);
    let dec = entry(&m2, "events", "202412");
    assert_eq!(dec.rows, 5);
    assert_eq!(restored(&db, &dec.piece, "r_dec").await, 5);

    let third = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    let m3 = manifest(&target, &third.id).await;
    assert!(m3.tables.iter().all(|t| t.table != "events"), "{m3:?}");
    clean(&target).await;
}

async fn sightings_do(db: &TempDb, query: &str) {
    db.clickhouse().query(query).execute().await.unwrap();
}

async fn sightings(db: &TempDb, partition: &str) -> u64 {
    db.clickhouse()
        .query(&format!(
            "SELECT count() FROM sightings WHERE _partition_id = '{partition}'"
        ))
        .fetch_one()
        .await
        .unwrap()
}

// Property (docs/spec/deploy.md#backup: `rows` is the count of the piece; race): rows that leave a partition after
// the `count()` of its table and before its `BACKUP` are not in `rows`. A merge of repeat rows (`OPTIMIZE ... FINAL`,
// as maintain runs it) and a lightweight `DELETE` (as `prune` runs it on `sightings`) run at that point of a base
// and of an increment; every entry of each manifest then restores to exactly its `rows`: 5 of the 10 rows of
// 202411, 0 of the 6 of 202412, and 3 of the 4 added to 202412. The rows of a lightweight `DELETE` from `events` before
// the run stay in the parts until a merge, and the manifest names the rows that a query sees: 4 of 6. Source of truth:
// the rows inserted, merged and deleted here, at a point of the run that the test holds (no clock), `count()` of
// `events`, and ClickHouse's RESTORE of each piece with its chain into a table whose merges are stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_are_the_rows_of_the_piece() {
    use bigbrotr_store::ops::Hooks;
    use bigbrotr_store::ops::backup::{Point, run_with};

    let db = TempDb::new().await;
    let target = target(&db).await;
    // The same 5 keys twice: two parts that a merge folds into 5 rows.
    insert(&db, NOV, 5, 0).await;
    insert(&db, NOV, 5, 0).await;
    insert(&db, DEC, 6, 0).await;
    let ch = db.clickhouse();
    ch.query(&format!(
        "DELETE FROM events WHERE created_at BETWEEN {DEC} AND {DEC} + 1"
    ))
    .execute()
    .await
    .unwrap();
    let parts: u64 = ch
        .query(
            "SELECT sum(rows) FROM system.parts \
             WHERE database = currentDatabase() AND table = 'events' AND active AND partition_id = '202412'",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(parts, 6, "the deleted rows are still in the parts");
    let other = super::another_store(&db).await;
    let t0 = start();
    let at = Point::Counted("sightings");
    let first = run_with(
        &other,
        &target,
        plan(t0),
        Hooks::awaiting(at, async {
            assert_eq!(sightings(&db, "202411").await, 10);
            sightings_do(&db, "OPTIMIZE TABLE sightings PARTITION ID '202411' FINAL").await;
            sightings_do(
                &db,
                &format!("DELETE FROM sightings WHERE created_at >= {DEC}"),
            )
            .await;
        }),
    )
    .await
    .unwrap();
    let m1 = manifest(&target, &first.id).await;
    assert_eq!(entry(&m1, "sightings", "202411").rows, 5, "{m1:?}");
    assert_eq!(entry(&m1, "sightings", "202412").rows, 0, "{m1:?}");
    assert_eq!(entry(&m1, "events", "202412").rows, 4, "{m1:?}");
    assert_eq!(rows(&db, "202412").await, 4);
    restores_to_its_rows(&db, &m1, "a").await;

    insert(&db, DEC, 4, 100).await;
    let second = run_with(
        &other,
        &target,
        plan(t0 + 60),
        Hooks::awaiting(at, async {
            assert_eq!(sightings(&db, "202412").await, 4);
            sightings_do(
                &db,
                &format!("DELETE FROM sightings WHERE created_at = {DEC} + 100"),
            )
            .await;
        }),
    )
    .await
    .unwrap();
    let m2 = manifest(&target, &second.id).await;
    let dec = entry(&m2, "sightings", "202412");
    assert_eq!((dec.rows, dec.chain.len()), (3, 1), "{dec:?}");
    // 202411 was not copied again: the entry of the first manifest, with the rows of its piece.
    assert_eq!(
        entry(&m2, "sightings", "202411"),
        entry(&m1, "sightings", "202411")
    );
    restores_to_its_rows(&db, &m2, "b").await;
    clean(&target).await;
}

// Property (race): a lightweight `DELETE` after the `BACKUP` of a partition and before the read of its rows does not
// change `rows`: the manifest names the 6 rows of the piece, which restores to 6, while the table holds 2. The next
// run copies the partition again, and its piece holds the 2. Source of truth: the rows inserted and deleted here, at
// a point of the run that the test holds (no clock), and ClickHouse's RESTORE of each piece with its chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_after_the_piece_is_written() {
    use bigbrotr_store::ops::Hooks;
    use bigbrotr_store::ops::backup::{Point, run_with};

    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 6, 0).await;
    let other = super::another_store(&db).await;
    let t0 = start();
    let at = Point::Copied("sightings");
    let first = run_with(
        &other,
        &target,
        plan(t0),
        Hooks::awaiting(at, async {
            sightings_do(
                &db,
                &format!("DELETE FROM sightings WHERE created_at >= {DEC} + 2"),
            )
            .await;
        }),
    )
    .await
    .unwrap();
    assert_eq!(sightings(&db, "202412").await, 2);
    let m1 = manifest(&target, &first.id).await;
    let dec = entry(&m1, "sightings", "202412");
    assert_eq!(dec.rows, 6, "{dec:?}");
    assert_eq!(
        restored_of(&db, "sightings", &dec.piece, "r_first").await,
        6
    );

    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let m2 = manifest(&target, &second.id).await;
    let dec = entry(&m2, "sightings", "202412");
    assert_eq!((dec.rows, dec.chain.len()), (2, 1), "{dec:?}");
    assert_eq!(
        restored_of(&db, "sightings", &dec.piece, "r_second").await,
        2
    );
    clean(&target).await;
}

/// The scratch database of the piece reads of `db`.
fn piece_database(db: &TempDb) -> String {
    format!("{}_piece", db.name())
}

/// The tables in the scratch database of `db`, by name; `None` when there is no such database.
async fn piece_database_tables(db: &TempDb) -> Option<Vec<String>> {
    let ch = db.clickhouse();
    let exists: u64 = ch
        .query("SELECT count() FROM system.databases WHERE name = ?")
        .bind(piece_database(db))
        .fetch_one()
        .await
        .unwrap();
    if exists == 0 {
        return None;
    }
    Some(
        ch.query("SELECT name FROM system.tables WHERE database = ? ORDER BY name")
            .bind(piece_database(db))
            .fetch_all()
            .await
            .unwrap(),
    )
}

/// Each role user reads the scratch table `events` of `db`, and ClickHouse refuses. `reader` is the reader of the test
/// (`TempDb::reader`: the grants of `reader`, and query slots of its own).
async fn role_users_are_refused(db: &TempDb) {
    let reader = db.reader().await;
    for user in ["collect", "census", reader.as_str()] {
        let refused = db
            .clickhouse_as(user)
            .query(&format!(
                "SELECT count() FROM {}.events",
                piece_database(db)
            ))
            .fetch_one::<u64>()
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("ACCESS_DENIED"), "{user}: {refused}");
    }
}

// Property (restricted, race, hostile; docs/spec/deploy.md#backup: the rows of a piece are read by a restore into the
// database `<record database>_piece`): no run leaves that database. While a run holds a restored piece in it, no role
// user reads it (`collect`, `census`, `reader`: ACCESS_DENIED), and a second `backup run` gets no job lock, exits 1
// and leaves the database as it is. A run killed between the restore and the drop leaves the database with its
// table, which still no role user reads; the next run drops it and passes with the rows of each piece. A database of
// that name that `backup run` did not make is not this command's: the run exits 1 and names it before any write at
// the target, and the database keeps its row. Source of truth: the grants that migrate gives, read by the engine;
// `system.databases` and `system.tables`; the files at the target; the rows written here. The kill is the drop of
// the run's future at its pause, which ends its session and its job lock; no step waits for a clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn piece_database_is_this_commands_only() {
    use bigbrotr_store::ops::Hooks;
    use bigbrotr_store::ops::backup::{Point, run_with};

    let db = TempDb::new().await;
    let target = target(&db).await;
    let ch = db.clickhouse();
    let scratch = piece_database(&db);
    insert(&db, DEC, 6, 0).await;
    let t0 = start();
    run(db.store(), &target, plan(t0)).await.unwrap();
    assert_eq!(piece_database_tables(&db).await, None);

    insert(&db, DEC, 3, 100).await;
    let other = super::another_store(&db).await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let killed = run_with(
        &other,
        &target,
        plan(t0 + 60),
        Hooks::awaiting(Point::Restored("events"), async {
            assert_eq!(
                piece_database_tables(&db).await,
                Some(vec!["events".to_owned()])
            );
            role_users_are_refused(&db).await;
            let second = Run {
                lock_wait: Duration::ZERO,
                ..plan(t0 + 120)
            };
            let busy = run(db.store(), &target, second).await.unwrap_err();
            assert!(
                busy.exit_code() == 1 && busy.to_string().contains("holds the job lock backup"),
                "{busy}"
            );
            assert_eq!(
                piece_database_tables(&db).await,
                Some(vec!["events".to_owned()])
            );
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }),
    );
    tokio::select! {
        ended = killed => panic!("the run ended: {ended:?}"),
        _ = rx => {}
    }
    assert_eq!(
        piece_database_tables(&db).await,
        Some(vec!["events".to_owned()])
    );
    role_users_are_refused(&db).await;
    let third = run(db.store(), &target, plan(t0 + 180)).await.unwrap();
    assert_eq!(piece_database_tables(&db).await, None);
    let m3 = manifest(&target, &third.id).await;
    assert_eq!(entry(&m3, "events", "202412").rows, 9);
    assert_eq!(entry(&m3, "sightings", "202412").rows, 9);

    for query in [
        format!("CREATE DATABASE {scratch}"),
        format!("CREATE TABLE {scratch}.mine (n UInt8) ENGINE = MergeTree ORDER BY n"),
        format!("INSERT INTO {scratch}.mine VALUES (7)"),
    ] {
        ch.query(&query).execute().await.unwrap();
    }
    let before: BTreeSet<String> = files(&target).await.into_iter().map(|(p, _)| p).collect();
    insert(&db, DEC, 1, 200).await;
    let e = run(db.store(), &target, plan(t0 + 240)).await.unwrap_err();
    let kept: Vec<u8> = ch
        .query(&format!("SELECT n FROM {scratch}.mine"))
        .fetch_all()
        .await
        .unwrap();
    ch.query(&format!("DROP DATABASE {scratch} SYNC"))
        .execute()
        .await
        .unwrap();
    assert_eq!(kept, [7]);
    assert_eq!(e.exit_code(), 1, "{e}");
    assert!(
        matches!(&e, Error::BackupFailed { detail, fix }
            if detail.contains(&scratch) && detail.contains("nothing was written") && fix.contains(&scratch)),
        "{e}"
    );
    let after: BTreeSet<String> = files(&target).await.into_iter().map(|(p, _)| p).collect();
    assert_eq!(before, after);
    clean(&target).await;
}

// Property (race; docs/spec/deploy.md#backup, "The rows of a piece"): a `RESTORE` into the scratch database that
// ClickHouse still runs for a killed run when the next run starts ends whole before that run drops the database: it
// ends RESTORED, never failed, and the run passes, leaves no scratch database and names the rows of its pieces.
// Source of truth: `system.backups`, where that RESTORE is RESTORING before the run and RESTORED after it;
// `system.databases`; the rows inserted here. The RESTORE is slowed by max_remote_read_network_bandwidth, so it still
// runs when the next run starts: the ids of the piece do not compress (640 KB), and the limit is 100 KB/s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scratch_drop_waits_for_a_running_restore() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    db.clickhouse()
        .query(&format!(
            "INSERT INTO events (id, created_at) SELECT \
               toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32), {DEC} + number \
             FROM numbers(20000)"
        ))
        .execute()
        .await
        .unwrap();
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    let name = format!(
        "S3(bb_backup, '{}/{}')",
        db.name(),
        entry(&m1, "events", "202412").piece
    );
    let ch = db.clickhouse();
    let scratch = piece_database(&db);
    ch.query(&format!(
        "CREATE DATABASE {scratch} COMMENT 'bigbrotr backup run: the rows of one piece'"
    ))
    .execute()
    .await
    .unwrap();
    // The piece reads of the first run restored from this piece too: the row of this RESTORE is read by its id.
    let (id, _): (String, i8) = ch
        .query(&format!(
            "RESTORE TABLE events AS {scratch}.events FROM {name} ASYNC"
        ))
        .with_setting("max_remote_read_network_bandwidth", "100000")
        .fetch_one()
        .await
        .unwrap();
    let status = "SELECT toString(status) FROM system.backups WHERE id = ?";
    let before: String = ch.query(status).bind(&id).fetch_one().await.unwrap();
    assert_eq!(before, "RESTORING");
    insert(&db, DEC, 5, 5_000).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let ended: String = ch.query(status).bind(&id).fetch_one().await.unwrap();
    assert_eq!(ended, "RESTORED");
    assert_eq!(piece_database_tables(&db).await, None);
    let m2 = manifest(&target, &second.id).await;
    assert_eq!(entry(&m2, "events", "202412").rows, 20_005);
    clean(&target).await;
}

// Property (hostile; docs/spec/deploy.md#backup, "The rows of a piece"): an increment on a chain that is damaged at
// the target is never named. With the base of 202411 gone and one data file of the base of 202412 gone, under the
// increments that the newest manifest names, the next run copies both partitions of `events` as a new base, and each
// entry of its manifest restores to exactly its `rows`. Source of truth: the rows inserted here, the files removed
// here with the target's own delete, and ClickHouse's RESTORE of each piece.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn increment_on_a_damaged_chain_becomes_a_base() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let t0 = start();
    insert(&db, NOV, 4, 0).await;
    insert(&db, DEC, 6, 0).await;
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    insert(&db, NOV, 2, 100).await;
    insert(&db, DEC, 3, 100).await;
    run(db.store(), &target, plan(t0 + 60)).await.unwrap();

    target
        .remove(&entry(&m1, "events", "202411").piece)
        .await
        .unwrap();
    let base = &entry(&m1, "events", "202412").piece;
    let data = files(&target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .find(|p| p.starts_with(&format!("{base}/data/")) && p.ends_with("/data.bin"))
        .unwrap();
    target.delete(&data).await.unwrap();

    insert(&db, NOV, 1, 200).await;
    insert(&db, DEC, 1, 200).await;
    let third = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    let events = third.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.bases, ["202411", "202412"], "{third:?}");
    assert!(events.increments.is_empty(), "{third:?}");
    let sightings = third
        .tables
        .iter()
        .find(|t| t.table == "sightings")
        .unwrap();
    assert_eq!(sightings.increments, ["202411", "202412"], "{third:?}");
    let m3 = manifest(&target, &third.id).await;
    for (month, rows) in [("202411", 7), ("202412", 10)] {
        let e = entry(&m3, "events", month);
        assert_eq!((e.rows, e.chain.len()), (rows, 0), "{e:?}");
        assert_eq!(entry(&m3, "sightings", month).chain.len(), 2);
    }
    restores_to_its_rows(&db, &m3, "d").await;
    assert_eq!(piece_database_tables(&db).await, None);
    clean(&target).await;
}

// Property (hostile; docs/spec/deploy.md#backup, "The rows of a piece"): a piece that does not restore when the run
// reads its rows is never named. The target refuses ClickHouse between the `BACKUP` of a base and its read (the secret
// of the collection changed, S3 answers 403): the run ends with exit 1 and names the restore. A data file of an
// increment cut to half its bytes at the target after its `BACKUP`: the read fails, and the run copies the partition
// again as a base and names that. The target refuses ClickHouse between the `BACKUP` of an increment and its read: the
// read fails, the copy as a base fails too, exit 1. A failed run leaves no scratch database and no manifest, and the
// next run removes what it wrote and names the rows inserted here. Source of truth: the S3 server, which refuses a wrong
// secret with 403; the file cut here with the target's own reads and writes; `system.databases`; the rows inserted
// here and ClickHouse's RESTORE of each named piece.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn piece_that_does_not_restore_is_never_named() {
    use bigbrotr_store::ops::Hooks;
    use bigbrotr_store::ops::backup::{Point, run_with};

    let db = TempDb::new().await;
    // `restores_to_its_rows` reads through `bb_backup`; the runs go through a collection of this test, which a step
    // makes refuse.
    target(&db)
        .await
        .write_collection(db.clickhouse())
        .await
        .unwrap();
    let own = OwnCollection::new(&db);
    let target = own.target(&db, SECRET).await;
    let refused = || {
        Hooks::awaiting(
            Point::Copied("sightings"),
            own.set("secret_access_key = 'wrong'"),
        )
    };
    let t0 = start();
    insert(&db, DEC, 6, 0).await;
    let e = run_with(db.store(), &target, plan(t0), refused())
        .await
        .unwrap_err();
    let base = format!("pieces/sightings/202412/{}", id_of(&db, t0).await);
    assert!(
        e.exit_code() == 1
            && e.to_string()
                .contains(&format!("restore the piece {base} to count its rows"))
            && e.to_string().contains("S3_ERROR"),
        "{e}"
    );
    assert_eq!(piece_database_tables(&db).await, None);
    assert!(all_manifests(&target).await.is_empty());
    let first = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    assert_eq!(first.expiry_before.incomplete, 1);

    insert(&db, DEC, 3, 100).await;
    let piece = format!("pieces/sightings/202412/{}", id_of(&db, t0 + 120).await);
    let cut = async {
        let (path, bytes) = files(&target)
            .await
            .into_iter()
            .find(|(p, _)| p.starts_with(&format!("{piece}/data/")) && p.ends_with(".bin"))
            .unwrap();
        target
            .put(&path, bytes[..bytes.len() / 2].to_vec())
            .await
            .unwrap();
    };
    let second = run_with(
        db.store(),
        &target,
        plan(t0 + 120),
        Hooks::awaiting(Point::Copied("sightings"), cut),
    )
    .await
    .unwrap();
    let done = |table: &str| second.tables.iter().find(|t| t.table == table).unwrap();
    assert_eq!(done("sightings").bases, ["202412"], "{second:?}");
    assert!(done("sightings").increments.is_empty(), "{second:?}");
    assert_eq!(done("events").increments, ["202412"], "{second:?}");
    let m2 = manifest(&target, &second.id).await;
    let e = entry(&m2, "sightings", "202412");
    assert_eq!(
        (e.piece.as_str(), e.rows, e.chain.len()),
        (piece.as_str(), 9, 0)
    );
    restores_to_its_rows(&db, &m2, "t").await;

    insert(&db, DEC, 1, 200).await;
    let e = run_with(db.store(), &target, plan(t0 + 180), refused())
        .await
        .unwrap_err();
    assert!(
        e.exit_code() == 1 && e.to_string().contains("S3_ERROR"),
        "{e}"
    );
    assert_eq!(piece_database_tables(&db).await, None);
    assert_eq!(all_manifests(&target).await.len(), 2);

    let last = run(db.store(), &target, plan(t0 + 240)).await.unwrap();
    assert_eq!(last.expiry_before.incomplete, 1);
    let m = manifest(&target, &last.id).await;
    for table in ["events", "sightings"] {
        assert_eq!(entry(&m, table, "202412").rows, 10);
    }
    restores_to_its_rows(&db, &m, "u").await;
    let failed = [id_of(&db, t0).await, id_of(&db, t0 + 180).await];
    assert!(
        files(&target)
            .await
            .iter()
            .all(|(p, _)| failed.iter().all(|id| !p.contains(id.as_str()))),
        "{failed:?}"
    );
    clean(&target).await;
}

/// The storage policies that ClickHouse holds for a database `<record>_piece` of the engine `Backup` on each piece of
/// `pieces`. ClickHouse names the policy of such a database by a hash of the database, the database in the backup and
/// the locator (`buildStoragePolicyName` of `DatabaseBackup.cpp`, each field with its length first; measured on
/// 26.8.59.11), and no restart-free statement removes one. The names of other databases are not read: the server is
/// shared, and a test of another checkout can leave its own.
async fn piece_policies(db: &TempDb, pieces: &BTreeSet<String>) -> Vec<String> {
    let field = |s: &str| format!("reinterpretAsFixedString(toUInt64(length({s}))), {s}");
    db.clickhouse()
        .query(&format!(
            "SELECT policy_name FROM system.storage_policies WHERE policy_name IN ( \
                 SELECT concat('__database_backup_config_', lower(hex(sipHash128(concat({}, {}, {}))))) \
                 FROM (SELECT concat('S3(bb_backup, \\'', ?, '/', arrayJoin(?), '\\')') AS locator)) \
             ORDER BY policy_name",
            field("concat(currentDatabase(), '_piece')"),
            field("currentDatabase()"),
            field("locator")
        ))
        .bind(db.name())
        .bind(pieces.iter().collect::<Vec<_>>())
        .fetch_all()
        .await
        .unwrap()
}

// Property (#1772, docs/spec/deploy.md#backup: the rows of a piece are read by a restore): the reads of 4 runs on an
// S3 target, 2 months of `events` and `sightings` and the ledger as a base and then 3 increments (the last on a chain
// of 3), leave no storage policy of a `Backup` database on any of their pieces: such a policy holds the opened piece,
// its chain and one S3 client per backup of the chain until the server restarts. Every entry still has the rows that
// a restore of its piece gives. Source of truth: `system.storage_policies` read by the engine, for the policy names
// that ClickHouse's own formula gives these pieces (the read through a `Backup` database left one per piece: 17 here,
// measured before the change); the rows inserted here and ClickHouse's RESTORE.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn piece_reads_leave_no_storage_policy() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let t0 = start();
    let mut pieces = BTreeSet::new();
    let mut last = None;
    for day in 0..4 {
        insert(&db, NOV, 5, 100 * day).await;
        insert(&db, DEC, 7, 100 * day).await;
        let done = run(
            db.store(),
            &target,
            plan(t0 + 60 * i64::try_from(day).unwrap()),
        )
        .await
        .unwrap();
        let m = manifest(&target, &done.id).await;
        pieces.extend(m.tables.iter().map(|e| e.piece.clone()));
        last = Some(m);
    }
    let last = last.unwrap();
    for (month, rows) in [("202411", 20), ("202412", 28)] {
        for table in ["events", "sightings"] {
            let e = entry(&last, table, month);
            assert_eq!((e.rows, e.chain.len()), (rows, 3), "{e:?}");
        }
    }
    restores_to_its_rows(&db, &last, "p").await;
    // 4 pieces of each of the 4 partitions, and the base of the ledger.
    assert_eq!(pieces.len(), 17, "{pieces:?}");
    assert_eq!(piece_policies(&db, &pieces).await, Vec::<String>::new());
    clean(&target).await;
}

/// Free space now on the disk of the storage policy `record` of the test engine, as `system.disks` gives it.
async fn record_disk_free(db: &TempDb) -> u64 {
    db.clickhouse()
        .query(
            "SELECT min(free_space) FROM system.disks WHERE name IN \
             (SELECT arrayJoin(disks) FROM system.storage_policies WHERE policy_name = 'record')",
        )
        .fetch_one()
        .await
        .unwrap()
}

/// The rows of `system.backups` of the `RESTORE`s from the folder of `db` at the target.
async fn restores_from(db: &TempDb) -> u64 {
    db.clickhouse()
        .query(
            "SELECT count() FROM system.backups WHERE startsWith(name, ?) \
             AND startsWith(toString(status), 'RESTOR')",
        )
        .bind(format!("S3(bb_backup, '{}/", db.name()))
        .fetch_one()
        .await
        .unwrap()
}

// Property (hostile; docs/spec/deploy.md#backup, "The rows of a piece"; must-fix 1 of the review of PR #1778 at
// d003ffe6): the restore that reads the rows of a new piece starts only while free space minus the piece stays above
// the history guard of `disk_free_min`. A run whose history guard is 10 GB above the free space now stops at its first
// piece read with exit 1 and says how much room it needs: it restored nothing (no `RESTORE` from its folder in
// `system.backups`, no scratch database), copied its one changed partition once and never again as a base, and wrote
// no manifest. A run with the guard 10 GB under the free space then passes: its expiry removes what the stopped run
// wrote, and each entry has the rows inserted here and restores to them. The failing input at size (a month of 85 GB
// with 160 GB free) is the unit test `a_month_of_events_restores_only_above_the_history_guard` of verify.rs. Source of
// truth: the free space of the disk of the policy `record` as `system.disks` gives it, read here (10 GB is far above
// what other users of the disk write during one run); `system.backups`; the rows inserted here; the files at the
// target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn piece_read_waits_for_room() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let t0 = start();
    insert(&db, NOV, 4, 0).await;
    insert(&db, DEC, 6, 0).await;
    run(db.store(), &target, plan(t0)).await.unwrap();

    insert(&db, DEC, 3, 100).await;
    let restores = restores_from(&db).await;
    let guard = |g: u64| Run {
        disk_free_min: DiskFreeMin::Bytes(g / 5 * 3),
        ..plan(t0 + 60)
    };
    let tight = guard(record_disk_free(&db).await + 10_000_000_000);
    let e = run(db.store(), &target, tight).await.unwrap_err();
    let text = e.to_string();
    assert_eq!(e.exit_code(), 1, "{text}");
    let stopped = id_of(&db, t0 + 60).await;
    assert!(
        text.contains(&format!(
            "backup run stops before it restores the piece pieces/sightings/202412/{stopped}"
        )) && text.contains(" above the history guard (")
            && text.contains(&format!("backup {stopped} is not complete")),
        "{text}"
    );
    assert_eq!(restores_from(&db).await, restores);
    assert_eq!(piece_database_tables(&db).await, None);
    let copies: (u64, u64) = db
        .clickhouse()
        .query(
            "SELECT count(), uniqExact(name) FROM system.backups WHERE startsWith(name, ?) \
             AND endsWith(name, ?) AND startsWith(toString(status), 'BACKUP')",
        )
        .bind(format!("S3(bb_backup, '{}/", db.name()))
        .bind(format!("/{stopped}')"))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(copies, (1, 1));
    assert_eq!(all_manifests(&target).await.len(), 1);

    let roomy = Run {
        at: t0 + 120,
        ..guard(record_disk_free(&db).await.saturating_sub(10_000_000_000))
    };
    let done = run(db.store(), &target, roomy).await.unwrap();
    assert_eq!(
        done.expiry_before,
        Expired {
            backups: 0,
            incomplete: 1,
            pieces: 1
        }
    );
    let m = manifest(&target, &done.id).await;
    for table in ["events", "sightings"] {
        assert_eq!(entry(&m, table, "202411").rows, 4);
        assert_eq!(entry(&m, table, "202412").rows, 9);
    }
    restores_to_its_rows(&db, &m, "w").await;
    assert!(
        files(&target)
            .await
            .iter()
            .all(|(p, _)| !p.contains(&stopped)),
        "{:?}",
        files(&target).await
    );
    clean(&target).await;
}

/// The `job` rows of the runs that took the job lock `backup`: each names its backup, and the row of a refusal none.
async fn backup_jobs(db: &TempDb) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM job WHERE name = 'backup' AND args ? 'id'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// The error of the last `backup run` that ended, as `status backup` reads it.
async fn last_error(db: &TempDb) -> Option<String> {
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let b = c.backup_status(SystemTime::now()).await.unwrap();
    let run = b.runs.iter().find(|r| r.by == job::BACKUP_RUN)?;
    assert_eq!((run.state, &run.id), (State::Failed, &None));
    run.error.clone()
}

/// Writes the credentials of the test S3 server as the file `path`, under the file rules of
/// docs/spec/security.md#secrets: `write` leaves mode 0666 less the umask, so the mode is set to 0600.
pub(crate) fn credentials_file(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, credentials()).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The `Facts` that the binary gives `backup run` for the target of `db`, with no configuration file, and the
/// credentials file that they name, written here; the caller removes it.
fn binary_facts(db: &TempDb) -> (Facts, std::path::PathBuf) {
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{}-credentials", db.name()));
    credentials_file(&file);
    let facts = Facts {
        backup_url: Some(target_url(db)),
        credentials: file.clone(),
        ..Facts::default()
    };
    (facts, file)
}

/// `backup run` of the binary with `facts`.
fn backup_run(facts: &Facts) -> BackupCmd {
    BackupCmd::Run {
        tag: None,
        facts: facts.clone(),
    }
}

/// `facts` with the configuration file `path`, checked, with a `disk_free_min` of 1 byte and the ClickHouse share of
/// `"6GB"`.
fn checked(facts: &Facts, path: &std::path::Path) -> Facts {
    Facts {
        config: Some(Checked {
            path: path.to_owned(),
            disk_free_min: DiskFreeMin::Bytes(1),
            clickhouse_share: super::SHARE_6GB,
        }),
        ..facts.clone()
    }
}

// Property (restricted; docs/spec/deploy.md#backup, "The rows of a piece"): `backup run` of the binary (`BackupCmd`)
// with no `disk_free_min`, because the app did not read the configuration file or the file did not pass its check,
// never guesses one: it is refused with exit 2 and names the key, before the job lock and before any write at the
// target; `backup verify` the same. The reason names both causes, which `Facts` cannot tell apart (review of #1813: the
// red gate of #1813 read the file, and the check refused it). Given the key, the same command passes. Source of truth:
// the reason that docs/spec/deploy.md#backup names, the files at the target and the `job` rows of PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_run_needs_disk_free_min() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let (facts, credentials_file) = binary_facts(&db);
    let verify = BackupCmd::Verify {
        id: None,
        all: false,
        facts: facts.clone(),
    };
    for (command, e) in [
        (
            "backup run",
            backup_run(&facts).run(db.store(), &mut |_| {}).await,
        ),
        ("backup verify", verify.run(db.store(), &mut |_| {}).await),
    ] {
        let e = e.unwrap_err();
        assert_eq!(e.exit_code(), 2, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "{command} needs disk_free_min of [resources], and the configuration file was not read or did not \
                 pass its check; nothing was written"
            )
        );
    }
    assert!(files(&target).await.is_empty());
    assert_eq!(backup_jobs(&db).await, 0);

    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{}-bigbrotr.toml", db.name()));
    std::fs::write(&file, "[collect]\n").unwrap();
    let Report::Run(done) = backup_run(&checked(&facts, &file))
        .run(db.store(), &mut |_| {})
        .await
        .unwrap()
    else {
        panic!("not the document of backup run")
    };
    assert!(done.ok);
    assert_eq!(
        entry(&manifest(&target, &done.id).await, "events", "202412").rows,
        2
    );
    assert_eq!(backup_jobs(&db).await, 1);
    // `--all` runs long, so its plan and its document say whether a person may stop it; one step has neither
    // (docs/spec/cli.md#output).
    for all in [true, false] {
        let verify = BackupCmd::Verify {
            id: Some(done.id.clone()),
            all,
            facts: checked(&facts, &file),
        };
        let mut plans = 0;
        let doc = verify.run(db.store(), &mut |_| plans += 1).await.unwrap();
        assert_eq!(plans, u32::from(all));
        let doc = serde_json::to_value(&doc).unwrap();
        let stop = serde_json::json!({
            "state": "safe",
            "detail": "the proofs of the partitions done stay; run again, it proves the others first"
        });
        assert_eq!(doc.get("stop"), all.then_some(&stop), "{doc}");
    }
    std::fs::remove_file(&file).unwrap();
    std::fs::remove_file(&credentials_file).unwrap();
    clean(&target).await;
}

// Property (review of #1813, finding on #607; docs/spec/deploy.md#backup: `backup run` takes `disk_free_min` from the
// configuration file and copies `bigbrotr.toml`; docs/spec/cli.md, the global option `-c`): `backup run` of the binary
// copies into the backup the file whose `disk_free_min` the app checked (`Checked::path`), byte for byte, and no other
// file: not the `BIGBROTR_CONFIG` of the process or `/etc/bigbrotr/bigbrotr.toml`, which `-c` overrides. Hostile: the
// file is gone when the copy reads it (removed after the check). Restricted: it is of mode 000 then. Each is refused
// with exit 2 and names the file, before the job lock and before any write at the target. Source of truth: the bytes
// written here, read back from the target, and the `job` rows of PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_run_copies_the_checked_file() {
    use std::os::unix::fs::PermissionsExt;
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let (facts, credentials_file) = binary_facts(&db);
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("{}-bigbrotr.toml", db.name()));
    let refused = |e: Error, kind: std::io::ErrorKind| {
        assert_eq!(e.exit_code(), 2, "{e}");
        assert!(
            e.to_string()
                .contains(&format!("{} cannot be read: {kind}", file.display())),
            "{e}"
        );
    };

    let gone = backup_run(&checked(&facts, &file))
        .run(db.store(), &mut |_| {})
        .await;
    refused(gone.unwrap_err(), std::io::ErrorKind::NotFound);
    let bytes = format!("# the file of -c, {}\n[collect]\n", db.name()).into_bytes();
    std::fs::write(&file, &bytes).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = backup_run(&checked(&facts, &file))
        .run(db.store(), &mut |_| {})
        .await;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    refused(
        unreadable.unwrap_err(),
        std::io::ErrorKind::PermissionDenied,
    );
    assert!(files(&target).await.is_empty());
    assert_eq!(backup_jobs(&db).await, 0);

    let Report::Run(done) = backup_run(&checked(&facts, &file))
        .run(db.store(), &mut |_| {})
        .await
        .unwrap()
    else {
        panic!("not the document of backup run")
    };
    assert!(done.ok);
    assert!(
        manifest(&target, &done.id)
            .await
            .config
            .contains(&"config/bigbrotr.toml".to_owned())
    );
    assert_eq!(
        target
            .get(&format!("backups/{}/config/bigbrotr.toml", done.id))
            .await
            .unwrap(),
        Some(bytes)
    );
    std::fs::remove_file(&file).unwrap();
    std::fs::remove_file(&credentials_file).unwrap();
    clean(&target).await;
}

// Property (review of #1845, finding on #607; docs/spec/deploy.md#backup): `backup run` copies `Checked::path`, which
// the check of the app has read once already, only when it is a regular file. Any other path is refused with exit 2
// and named, before the job lock and before any write at the target: a second read of it does not give the checked
// bytes. Hostile: `-c /dev/stdin` from a pipe that the check has drained (`/proc/self/fd/<n>`, where `/dev/stdin`
// leads), and a device; before the fix the run exited 0 with an empty `config/bigbrotr.toml`. Race: the checked file
// is a FIFO by the time of the copy (a file swapped for one, or `-c` of a FIFO that a loop writes), and a later writer
// waits on it; before the fix the copy held that writer's bytes, and with no writer it waited for one, before the job
// lock. Restricted: the folder of the file is of mode 000, so the type of the file cannot be read. Source of truth: the
// file types of the paths made here, the files at the target and the `job` rows of PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_run_copies_only_a_regular_file() {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let (facts, credentials_file) = binary_facts(&db);
    let refused = |e: Error, path: &std::path::Path, why: &str| {
        assert_eq!(e.exit_code(), 2, "{e}");
        assert!(
            e.to_string().contains(&format!("{} {why}", path.display())),
            "{e}"
        );
    };
    let bytes = b"[collect]\n";
    let not_regular = "is not a regular file";

    let (mut reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(bytes).unwrap();
    drop(writer);
    let mut read = Vec::new();
    reader.read_to_end(&mut read).unwrap();
    assert_eq!(read, bytes, "the check reads the pipe");
    let stdin = std::path::PathBuf::from(format!("/proc/self/fd/{}", reader.as_raw_fd()));
    for path in [stdin.as_path(), std::path::Path::new("/dev/null")] {
        let e = backup_run(&checked(&facts, path))
            .run(db.store(), &mut |_| {})
            .await;
        refused(e.unwrap_err(), path, not_regular);
    }
    drop(reader);

    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(db.name());
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("bigbrotr.toml");
    let fifo = dir.join("fifo");
    std::fs::write(&file, bytes).unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        bytes,
        "the check reads the file"
    );
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo: {made}");
    std::fs::rename(&fifo, &file).unwrap();
    let later = b"# a later writer\n";
    // Its open waits for a reader: the copy before the fix, or the read of the test below.
    let writer = std::thread::spawn({
        let file = file.clone();
        move || std::fs::write(file, later)
    });
    let e = backup_run(&checked(&facts, &file))
        .run(db.store(), &mut |_| {})
        .await;
    refused(e.unwrap_err(), &file, not_regular);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        later,
        "the writer still waits"
    );
    writer.join().unwrap().unwrap();

    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, bytes).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let e = backup_run(&checked(&facts, &file))
        .run(db.store(), &mut |_| {})
        .await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let denied = std::io::ErrorKind::PermissionDenied;
    refused(e.unwrap_err(), &file, &format!("cannot be read: {denied}"));

    assert!(files(&target).await.is_empty());
    assert_eq!(backup_jobs(&db).await, 0);
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_file(&credentials_file).unwrap();
    clean(&target).await;
}

/// Asserts that `backup run`, `backup verify` and `backup list` of the binary with `facts` each stop at the credentials
/// file of `facts` with `rule`: exit 2 and the text `the backup credentials file <path>: <rule>`, which holds no byte of
/// the file. Nothing is written at `target`, and the job lock `backup` is never taken.
async fn credentials_refused(db: &TempDb, target: &Target, facts: &Facts, rule: &str) {
    let commands = [
        ("backup run", backup_run(facts)),
        (
            "backup verify",
            BackupCmd::Verify {
                id: None,
                all: false,
                facts: facts.clone(),
            },
        ),
        (
            "backup list",
            BackupCmd::List {
                from: None,
                page: Page::default(),
                facts: facts.clone(),
            },
        ),
    ];
    for (name, command) in commands {
        let Err(e) = command.run(db.store(), &mut |_| {}).await else {
            panic!("{name}, {rule}: the file was used");
        };
        assert_eq!(e.exit_code(), 2, "{name}: {e}");
        assert!(
            !e.to_string().contains(SECRET) && !format!("{e:?}").contains(SECRET),
            "{name}, {rule}: the error holds a byte of the file"
        );
        let head = format!(
            "the backup credentials file {}: {rule}",
            facts.credentials.display()
        );
        assert!(e.to_string().starts_with(&head), "{name}: {e}");
        if name == "backup run" {
            assert_eq!(last_error(db).await, Some(e.to_string()));
        }
    }
    assert!(
        files(target).await.is_empty(),
        "{rule}: written at the target"
    );
    assert_eq!(backup_jobs(db).await, 0, "{rule}: the job lock was taken");
}

// Property (`key_file_rules` for the backup credentials, docs/spec/security.md#secrets "File rules"; #1890): `backup
// run`, `backup verify` and `backup list` of the binary read `backup_credentials` under the file rules. A file that is
// missing, a FIFO, of 4097 bytes or group-readable (0640), each with the right credentials in it, is refused with exit
// 2 and `the backup credentials file <path>: <rule>`, which holds no byte of the file, before the job lock and before
// any write at the target. Hostile: a writer waits on the FIFO with the right credentials. The commands never open the
// FIFO, so a FIFO with no writer never blocks them, and the bytes of the writer still wait for the read of the test.
// Before the fix each of these files was used. The same file with mode 0600 is used: `backup run` passes. Source of
// truth: the rules of the spec, the modes and file types made here, the files at the target and the `job` rows of
// PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn key_file_rules() {
    use std::os::unix::fs::PermissionsExt;
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let dir =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-secrets", db.name()));
    std::fs::create_dir(&dir).unwrap();
    let config = dir.join("bigbrotr.toml");
    std::fs::write(&config, "[collect]\n").unwrap();
    let file = dir.join("backup_credentials");
    let facts = checked(
        &Facts {
            backup_url: Some(target_url(&db)),
            credentials: file.clone(),
            ..Facts::default()
        },
        &config,
    );
    let mode =
        |m: u32| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(m)).unwrap();

    credentials_refused(&db, &target, &facts, "missing").await;

    let made = std::process::Command::new("mkfifo")
        .arg(&file)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo: {made}");
    mode(0o600);
    // Its open waits for a reader: a command that opens the FIFO, or the read of the test below.
    let writer = std::thread::spawn({
        let file = file.clone();
        move || std::fs::write(file, credentials())
    });
    credentials_refused(&db, &target, &facts, "a FIFO, not a regular file").await;
    assert!(
        std::fs::read(&file).unwrap() == credentials().as_bytes(),
        "the writer still waits"
    );
    writer.join().unwrap().unwrap();
    std::fs::remove_file(&file).unwrap();

    let mut large = credentials().trim_end().as_bytes().to_vec();
    large.resize(4096, b' ');
    large.push(b'\n');
    std::fs::write(&file, &large).unwrap();
    mode(0o600);
    credentials_refused(&db, &target, &facts, "more than 4096 bytes").await;

    std::fs::write(&file, credentials()).unwrap();
    mode(0o640);
    credentials_refused(&db, &target, &facts, "mode 0640: ").await;
    mode(0o600);
    let Report::Run(done) = backup_run(&facts)
        .run(db.store(), &mut |_| {})
        .await
        .unwrap()
    else {
        panic!("not the document of backup run")
    };
    assert!(done.ok);
    assert_eq!(
        entry(&manifest(&target, &done.id).await, "events", "202412").rows,
        2
    );
    assert_eq!(backup_jobs(&db).await, 1);
    std::fs::remove_dir_all(&dir).unwrap();
    clean(&target).await;
}

/// Every complete manifest at the target, oldest first.
async fn all_manifests(target: &Target) -> Vec<Manifest> {
    let mut out = Vec::new();
    for id in target.children("backups").await.unwrap() {
        if target
            .get(&format!("backups/{id}/BACKUP.json"))
            .await
            .unwrap()
            .is_some()
        {
            out.push(manifest(target, &id).await);
        }
    }
    out
}

/// The restores of `every_kept_backup_restores` that run at once. Each is a piece of its own into a table of its own,
/// and waits mostly for the target and the disk.
const RESTORES_AT_ONCE: usize = 8;

/// Every partition of every manifest at the target restores to the rows its manifest names. A piece restored with
/// its chain is the same rows for each manifest that names it, so each distinct piece is restored once per call and
/// checked against every entry that names it. Each call restores from the target again: a count kept from an earlier
/// call would pass for a piece that a later expiry deleted while a kept manifest still names it. `n` counts the
/// restores of the test, so each restore has a table name of its own.
async fn every_kept_backup_restores(db: &TempDb, target: &Target, n: &mut u32) -> usize {
    use futures_util::StreamExt;

    let all = all_manifests(target).await;
    let pieces: BTreeSet<(String, String)> = all
        .iter()
        .flat_map(|m| &m.tables)
        .map(|e| (e.table.clone(), e.piece.clone()))
        .collect();
    let first = *n + 1;
    *n += u32::try_from(pieces.len()).unwrap();
    let rows: BTreeMap<(String, String), u64> =
        futures_util::stream::iter(pieces.into_iter().zip(first..))
            .map(|((table, piece), i)| async move {
                let name = format!("r_expiry_{i}");
                let count = restored_of(db, &table, &piece, &name).await;
                db.clickhouse()
                    .query(&format!("DROP TABLE {name} SYNC"))
                    .execute()
                    .await
                    .unwrap();
                ((table, piece), count)
            })
            .buffer_unordered(RESTORES_AT_ONCE)
            .collect()
            .await;
    for m in &all {
        for e in &m.tables {
            assert_eq!(
                rows[&(e.table.clone(), e.piece.clone())],
                e.rows,
                "backup {}: {}/{} on {}",
                m.id,
                e.table,
                e.partition,
                e.piece
            );
        }
    }
    all.len()
}

// Property (`backup_expiry_keeps_bases`, docs/spec/deploy.md#backup, EXIT v0.3 row 16): 40 simulated days of one
// backup a day, with rows each day into 2025-01, the month 2025-02 unchanged since day 0, and `prune --before 2025-01`
// on day 20, which drops 2024-11 and 2024-12. On day 36 and day 40 the target holds the backups of the last 35 days
// and each of them restores, partition by partition, to the rows of its manifest; the unchanged month keeps its one
// base piece of day 0 though the backup of day 0 is gone; no manifest after day 20 names a dropped partition. On day
// 55, once no kept manifest names the dropped partitions, no file of their pieces is left. Source of truth: the
// record of `prune::setup`, the days written here, ClickHouse's RESTORE of each piece with its chain, and the listing
// of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_expiry_keeps_bases() {
    use super::prune::{M, month, prune_m, setup_in};
    // The record writes its parts with no fsync: the property is what the pieces hold, not how durably the record is
    // written, and with fsync the inserts of each day waited for the disk (#1957).
    let (db, _, _) = setup_in(TempDb::without_fsync().await).await;
    let target = target(&db).await;
    let t0 = start();
    let m_start = month(M).start_s();
    let mut unchanged = None;
    let mut restores = 0;
    for day in 0..=40u64 {
        if day == 20 {
            prune_m(db.store()).await.unwrap();
        }
        // Into `events` alone: one new piece a day, and each piece costs the run a `BACKUP` and a restore read of
        // its rows (#1957). Each record table takes the same path in the run; `sightings` keeps its rows of the setup.
        insert_into(&db, &["events"], m_start, 2, 100_000 + day * 10).await;
        let at = t0 + i64::try_from(day * 86_400).unwrap();
        let done = run(db.store(), &target, plan(at)).await.unwrap();
        let m = manifest(&target, &done.id).await;
        let feb = entry(&m, "events", "202502").piece.clone();
        assert_eq!(
            unchanged.get_or_insert_with(|| feb.clone()),
            &feb,
            "day {day}"
        );
        assert_eq!(
            pruned_entries(&m).is_empty(),
            day >= 20,
            "day {day}: {:?}",
            pruned_entries(&m)
        );
        if day == 36 || day == 40 {
            let kept = every_kept_backup_restores(&db, &target, &mut restores).await;
            assert_eq!(
                kept, 36,
                "day {day}: the backups of the last 35 days and of today"
            );
            let oldest = all_manifests(&target).await.first().map(|m| m.id.clone());
            let cutoff = id_of(&db, t0 + i64::try_from((day - 35) * 86_400).unwrap()).await;
            assert_eq!(
                oldest,
                Some(cutoff),
                "day {day}: the oldest kept backup is that of 35 days ago"
            );
        }
    }
    assert!(
        !pruned_pieces(&target).await.is_empty(),
        "the kept backups of days 5 to 19 still name them"
    );
    let last = run(db.store(), &target, plan(t0 + 55 * 86_400))
        .await
        .unwrap();
    assert!(pruned_entries(&manifest(&target, &last.id).await).is_empty());
    assert_eq!(pruned_pieces(&target).await, Vec::<String>::new());
    every_kept_backup_restores(&db, &target, &mut restores).await;
    clean(&target).await;
}

/// The committed schema `crates/store/schemas/<file>`.
pub(crate) fn committed(file: &str) -> Value {
    let path = format!("{}/schemas/{file}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

// Property (#1985, docs/spec/api.md#documents, "Committed schemas"): the documents that `backup run --json`, `backup
// list --json` and `restore --json` print for one backup and its restore into new engines, and the `BACKUP.json` of
// that backup, each validate against its committed schema with no key beyond it, and each command document starts
// with "format" then "ok". Hostile: a key that the schema does not name, at the top or in an item, is an error that names
// it. Source of truth: the committed files crates/store/schemas/{backup.run,backups,restore,backup}-1.json, read
// as JSON Schema by `schema_errors`, and docs/spec/cli.md#json-contract.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn json_matches_schema() {
    use bigbrotr_store::ops::OpsReport;
    use bigbrotr_store::ops::backup::list;

    let a = TempDb::new().await;
    super::record(&a, &bigbrotr_replay::fixtures::synthetic(3)).await;
    let target = target(&a).await;
    let done = run(a.store(), &target, plan(start())).await.unwrap();
    let id = done.id.clone();
    let listed = list::page(a.store(), &target, usize::MAX, None)
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    let manifest = target
        .get(&format!("backups/{id}/BACKUP.json"))
        .await
        .unwrap()
        .unwrap();
    let restored = super::restore::on_a_new_host(&target, &id).await;
    assert!(restored.ok, "{restored:?}");
    let documents = [
        (
            "backup.run-1.json",
            super::json(&OpsReport::Backup(Report::Run(done))),
        ),
        (
            "backups-1.json",
            super::json(&OpsReport::Backup(Report::List(listed))),
        ),
        (
            "restore-1.json",
            super::json(&OpsReport::Restore(Box::new(restored))),
        ),
        ("backup-1.json", String::from_utf8(manifest).unwrap()),
    ];
    for (file, text) in &documents {
        let schema = committed(file);
        let value: Value = serde_json::from_str(text).unwrap();
        // `BACKUP.json` is a file with lines, not a command document.
        if *file != "backup-1.json" {
            let format = value["format"].as_str().unwrap();
            assert!(
                text.starts_with(&format!("{{\"format\":\"{format}\",\"ok\":")),
                "{file}: {text}"
            );
        }
        assert_eq!(
            super::schema_errors(&schema, &schema, &value, file),
            Vec::<String>::new(),
            "{text}"
        );
    }

    let schema = committed("backup-1.json");
    let mut planted: Value = serde_json::from_str(&documents[3].1).unwrap();
    planted["planted"] = Value::from(1);
    planted["tables"][0]["planted"] = Value::from(1);
    let mut errors = super::schema_errors(&schema, &schema, &planted, "backup-1.json");
    errors.sort();
    assert_eq!(
        errors,
        [
            "backup-1.json.planted: not in the schema",
            "backup-1.json.tables[0].planted: not in the schema"
        ]
    );
    clean(&target).await;
}

/// The keys of the settled backup documents that tests/acceptance/v0.3-restore.sh reads, with the JSON type of each:
/// (file, key, type). A key of an item of an array has `[]` after the array (`tables[].rows`). Listed by hand from the
/// jq lines of the script; `epoch.insert_day` is `epoch.ins` in the script until #2388.
const READ_KEYS: [(&str, &str, &str); 17] = [
    ("backup.run-1.json", "format", "string"),
    ("backup.run-1.json", "ok", "boolean"),
    ("backup.run-1.json", "id", "string"),
    ("backups-1.json", "items", "array"),
    ("backups-1.json", "items[].id", "string"),
    ("restore-1.json", "format", "string"),
    ("restore-1.json", "orphans_removed", "integer"),
    ("backup-1.json", "format", "string"),
    ("backup-1.json", "tables", "array"),
    ("backup-1.json", "tables[].table", "string"),
    ("backup-1.json", "tables[].partition", "string"),
    ("backup-1.json", "tables[].rows", "integer"),
    ("backup-1.json", "postgres", "array"),
    ("backup-1.json", "postgres[].table", "string"),
    ("backup-1.json", "postgres[].rows", "integer"),
    ("backup-1.json", "epoch", "object"),
    ("backup-1.json", "epoch.insert_day", "string"),
];

/// The `format` value that the script compares, per file.
const READ_FORMATS: [(&str, &str); 3] = [
    ("backup.run-1.json", "bigbrotr.backup.run/1"),
    ("restore-1.json", "bigbrotr.restore/1"),
    ("backup-1.json", "bigbrotr.backup/1"),
];

/// `schema` with each `$ref` followed into `root`.
fn follow<'a>(root: &'a Value, mut schema: &'a Value) -> Option<&'a Value> {
    while let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        schema = root.pointer(r.trim_start_matches('#'))?;
    }
    Some(schema)
}

/// The schema of the key `path` (`READ_KEYS`) in the document schema `root`; `None` when it names no such key.
fn key_schema<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut at = follow(root, root)?;
    for word in path.split('.') {
        let (key, item) = word.strip_suffix("[]").map_or((word, false), |k| (k, true));
        at = follow(root, at.get("properties")?.get(key)?)?;
        if item {
            at = follow(root, at.get("items")?)?;
        }
    }
    Some(at)
}

/// The keys of `READ_KEYS` and the values of `READ_FORMATS` that the schemas of `files` lack, in the order of the lists.
fn unread(files: &BTreeMap<&str, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for (file, key, want) in READ_KEYS {
        let types: Vec<&str> = match key_schema(&files[file], key).map(|s| s.get("type")) {
            None => {
                out.push(format!("{file}: {key}: missing"));
                continue;
            }
            Some(Some(Value::String(t))) => vec![t.as_str()],
            Some(Some(Value::Array(a))) => a.iter().filter_map(Value::as_str).collect(),
            Some(_) => Vec::new(),
        };
        if !types.contains(&want) {
            out.push(format!("{file}: {key}: {types:?}, not {want}"));
        }
    }
    for (file, format) in READ_FORMATS {
        let values = key_schema(&files[file], "format").and_then(|s| s.get("enum"));
        if !values
            .and_then(Value::as_array)
            .is_some_and(|v| v.iter().any(|v| v == format))
        {
            out.push(format!("{file}: format: no value {format}"));
        }
    }
    out
}

// Property (#1985): each committed schema of a backup document has each key that the held-out script of
// docs/EXIT.md#v0.3 row 5 reads, with the type it reads, and the `format` value it compares; a schema without one of
// them, or with another type or value, fails the check, which names it. Source of truth: the keys of
// tests/acceptance/v0.3-restore.sh, listed by hand in `READ_KEYS` and `READ_FORMATS`; the committed files.
#[test]
fn schemas_hold_the_read_keys() {
    let files: BTreeMap<&str, Value> = [
        "backup.run-1.json",
        "backups-1.json",
        "restore-1.json",
        "backup-1.json",
    ]
    .into_iter()
    .map(|f| (f, committed(f)))
    .collect();
    assert_eq!(unread(&files), Vec::<String>::new());

    let mut planted = files.clone();
    let list = planted.get_mut("backups-1.json").unwrap();
    list["$defs"]["Item"]["properties"]["id"]["type"] = Value::from("integer");
    let manifest = planted.get_mut("backup-1.json").unwrap();
    manifest["$defs"]["TableEntry"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("rows");
    manifest["$defs"]["ManifestFormat"]["enum"] = serde_json::json!(["bigbrotr.backup/2"]);
    assert_eq!(
        unread(&planted),
        [
            "backups-1.json: items[].id: [\"integer\"], not string",
            "backup-1.json: tables[].rows: missing",
            "backup-1.json: format: no value bigbrotr.backup/1",
        ]
    );
}

// Property: before `.env` names a target (`BIGBROTR_BACKUP_URL` unset, or empty as Compose gives a line that `.env`
// does not have), `backup list --from s3://...` lists the backups at that target, on engines with no table too; with a
// target set, a `--from` that names another one exits 2 and one that names the same lists it, by the rule of `restore
// --from`. `restore --list` is no command: exit 2. Source of truth: docs/spec/cli.md#backup, the id of the backup made
// here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_from_before_env() {
    use super::restore::command;
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let done = run(db.store(), &target, plan(start())).await.unwrap();
    let (set, credentials_file) = binary_facts(&db);
    let url = target_url(&db);
    let fresh = TempDb::unmigrated().await;
    let listed = async |store: &Store, backup_url: Option<&str>| {
        let facts = Facts {
            backup_url: backup_url.map(str::to_owned),
            ..set.clone()
        };
        match command(store, &["backup", "list", "--from", &url], &facts).await {
            Ok(OpsReport::Backup(Report::List(doc))) => {
                doc.items.into_iter().map(|i| i.id).collect::<Vec<_>>()
            }
            other => panic!("{other:?}"),
        }
    };
    for (store, backup_url) in [
        (db.store(), None),
        (db.store(), Some("")),
        (fresh.store(), None),
        (db.store(), Some(url.as_str())),
    ] {
        let ids = Box::pin(listed(store, backup_url)).await;
        assert_eq!(ids, [done.id.as_str()]);
    }

    let other = url.replacen("bigbrotr-test", "bigbrotr-other", 1);
    for args in [
        &["backup", "list", "--from", &other][..],
        &["restore", "--list"],
    ] {
        let (code, text) = command(db.store(), args, &set).await.unwrap_err();
        assert_eq!(code, 2, "{args:?}: {text}");
    }
    std::fs::remove_file(&credentials_file).unwrap();
    clean(&target).await;
}

/// The run `run` of the ranking at insert day 20,800, `converged` or not, with two keys in `rank` when it converged: as
/// the ranking job leaves them (docs/spec/statistics.md#rank).
pub(crate) async fn ranking_run(db: &TempDb, run: u32, converged: bool) {
    let mut sql = vec![format!(
        "INSERT INTO rank_runs SELECT {run}, 20800, '2026-12-13 02:00:00.000', '2026-12-13 02:00:1{run}.500', \
         [unhex(repeat('01', 32)), unhex(repeat('02', 32))], unhex(repeat('ee', 32)), 1, 3, 2, 1, 4, 1, 80, 0.5, \
         {}, 2, 0.625, unhex(repeat('00', 32))",
        u8::from(converged)
    )];
    if converged {
        sql.push(format!(
            "INSERT INTO rank SELECT {run}, unhex(repeat('0{n}', 32)), number, 0.625 - number / 4, 100 - number * 50, \
             number + 1, {run}, 77, 3, 2, 1, 1, 4 FROM numbers(2)",
            n = 1 + run % 2
        ));
    }
    for q in sql {
        db.clickhouse().query(&q).execute().await.unwrap();
    }
}

/// The rows of `rank_runs`, of `rank` and of `bb.rank` on `db`, each in hex: the keys in them are no text.
async fn ranking(db: &TempDb) -> [Vec<String>; 3] {
    let target = bigbrotr_store::migrations::Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    };
    let mut out = [const { Vec::new() }; 3];
    for (rows, from) in out.iter_mut().zip([
        "bigbrotr.rank_runs ORDER BY run",
        "bigbrotr.rank ORDER BY run, node",
        "bb.rank ORDER BY position",
    ]) {
        *rows = db
            .clickhouse()
            .query(&target.statement(&format!(
                "SELECT hex(formatRowNoNewline('JSONCompactEachRow', *)) FROM (SELECT * FROM {from})"
            )))
            .fetch_all()
            .await
            .unwrap();
    }
    out
}

// Property (docs/spec/deploy.md#backup, "What a backup holds"): a backup holds the ranking, by the storage policy of its
// tables: `rank_runs` with a run that did not converge, and the kept runs of `rank`. A restore on empty engines gives
// the same rows and the same answer of `bb.rank`. A partition that maintain dropped between two backups is in the second
// one no more, and the kept one stays on its piece. Restricted: a backup of an installation with no run, and one whose
// manifest names neither table (as a build before them wrote it), verify and restore, and give no ranking. Source of
// truth: the rows of A, read before the restore; the runs written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rank_runs_come_back() {
    use bigbrotr_store::ops::backup::verify::{self, Ended, Scope, Verify};
    let a = TempDb::new().await;
    let target = target(&a).await;
    let t0 = start();
    let verified = async |id: &str| {
        let v = Verify {
            disk_free_min: DiskFreeMin::Bytes(1),
            lock_wait: Duration::from_secs(5),
            sample: 1,
            daily: false,
        };
        let ended = verify::run(a.store(), &target, Some(id), Scope::All, &v)
            .await
            .unwrap();
        assert!(matches!(&ended, Ended::Done(doc) if doc.ok), "{ended:?}");
    };
    let restored = async |id: &str| {
        let b = TempDb::unmigrated().await;
        let doc = super::restore::onto(&b, &target, id).await.unwrap();
        assert!(doc.ok, "{doc:?}");
        ranking(&b).await
    };
    let named = |m: &Manifest| -> Vec<(String, String)> {
        m.tables
            .iter()
            .filter(|e| e.table.starts_with("rank"))
            .map(|e| (e.table.clone(), e.partition.clone()))
            .collect()
    };
    let parts = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        list.iter()
            .map(|(t, p)| ((*t).to_owned(), (*p).to_owned()))
            .collect()
    };

    let none = run(a.store(), &target, plan(t0)).await.unwrap();
    assert_eq!(named(&manifest(&target, &none.id).await), parts(&[]));
    verified(&none.id).await;
    assert_eq!(
        restored(&none.id).await,
        [const { Vec::<String>::new() }; 3]
    );

    for (n, converged) in [(1, true), (2, false), (3, true)] {
        ranking_run(&a, n, converged).await;
    }
    // What a run that goes on fills: no table of the record.
    for q in [
        "CREATE TABLE rank_slice AS rank",
        "INSERT INTO rank_slice SELECT * FROM rank",
    ] {
        a.clickhouse().query(q).execute().await.unwrap();
    }
    let first = run(a.store(), &target, plan(t0 + 60)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    assert_eq!(
        named(&m1),
        parts(&[("rank", "1"), ("rank", "3"), ("rank_runs", "all")])
    );
    let before = ranking(&a).await;
    assert_eq!(before.each_ref().map(Vec::len), [3, 4, 2]);
    verified(&first.id).await;
    assert_eq!(restored(&first.id).await, before);

    ranking_run(&a, 4, true).await;
    a.clickhouse()
        .query("ALTER TABLE rank DROP PARTITION 1")
        .execute()
        .await
        .unwrap();
    let second = run(a.store(), &target, plan(t0 + 120)).await.unwrap();
    let m2 = manifest(&target, &second.id).await;
    assert_eq!(
        named(&m2),
        parts(&[("rank", "3"), ("rank", "4"), ("rank_runs", "all")])
    );
    assert_eq!(entry(&m2, "rank", "3"), entry(&m1, "rank", "3"));
    let after = ranking(&a).await;
    assert_eq!(after.each_ref().map(Vec::len), [4, 4, 2]);
    assert_eq!(restored(&second.id).await, after);

    let mut old = m2.clone();
    old.tables.retain(|e| !e.table.starts_with("rank"));
    target
        .put(
            &format!("backups/{}/BACKUP.json", second.id),
            serde_json::to_vec(&old).unwrap(),
        )
        .await
        .unwrap();
    verified(&second.id).await;
    assert_eq!(
        restored(&second.id).await,
        [const { Vec::<String>::new() }; 3]
    );
    clean(&target).await;
}
