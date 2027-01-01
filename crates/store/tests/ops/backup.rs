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
use bigbrotr_store::ops::Hooks;
use bigbrotr_store::ops::backup::list::Unreadable;
use bigbrotr_store::ops::backup::manifest::{KEEP_DAYS, Manifest};
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{self, Scope};
use bigbrotr_store::ops::backup::{ConfigFile, Point, Run, RunDoc, run, run_with};
use bigbrotr_store::ops::restore;
use bigbrotr_store::pg::rows::job::State;
use bigbrotr_store::testkit::TempDb;

use bytes::Bytes;
use http_body_util::Full;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};

use tokio::sync::OnceCell;

const BUCKET: &str = "bigbrotr-test";
/// The one key of the test S3 server (compose.yaml, `s3-identities`).
const KEY: &str = "bigbrotr-test";
pub(crate) const SECRET: &str = "bigbrotr-test-secret";

/// 2024-11-01 and 2024-12-01, UTC: two months of `events` and `copy_changes`.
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
    target.delete("INSTALLATION.json").await.unwrap();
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
pub(crate) struct OwnCollection {
    name: String,
    ch: clickhouse::Client,
}

impl OwnCollection {
    pub(crate) fn new(db: &TempDb) -> OwnCollection {
        OwnCollection {
            name: format!("bb_backup_{}", db.name()),
            ch: db.clickhouse().clone(),
        }
    }

    /// The target of `db` through this collection, with the test key and `secret`.
    pub(crate) async fn target(&self, db: &TempDb, secret: &str) -> Target {
        s3_up(db).await;
        let url = format!("s3://{BUCKET}/{}?endpoint={}", db.name(), endpoint());
        Target::parse(&url, || Ok(format!("{KEY} {secret}\n")))
            .unwrap()
            .in_collection(&self.name)
    }

    pub(crate) async fn set(&self, keys: &str) {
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
        keep_days: Some(KEEP_DAYS),
        take_over: false,
        lock_wait: Duration::from_secs(5),
        daily: false,
        // Half a minute at a target that is away, not the ten minutes of a command.
        s3_tries: 12,
    }
}

pub(crate) async fn insert(db: &TempDb, month: u64, n: u64, from: u64) {
    insert_into(db, &["events", "copy_changes"], month, n, from).await;
}

/// `n` rows into each of `tables`, at the seconds `month + from` onward.
async fn insert_into(db: &TempDb, tables: &[&str], month: u64, n: u64, from: u64) {
    for table in tables {
        db.clickhouse()
            .query(&format!(
                "INSERT INTO {table} (kind, created_at) SELECT 1, {month} + {from} + number FROM numbers({n})"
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
pub(crate) async fn restored(db: &TempDb, piece: &str, name: &str) -> u64 {
    restored_of(db, "events", piece, name).await
}

/// The rows of `piece` (one partition of `table`), restored with its chain by ClickHouse into the table `name`. The
/// table is made first and its merges are stopped, so no merge of repeat rows runs between the restore and the count.
/// It writes its parts and its metadata file with no fsync: the copy is read once and dropped, and with the settings of
/// the record table the restore waits for the disk at each part.
pub(crate) async fn restored_of(db: &TempDb, table: &str, piece: &str, name: &str) -> u64 {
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
    // choice, so the test writes that chain into the newest manifest, with the files of the piece at the place of each.
    let mut m3 = m3;
    let at = m3
        .tables
        .iter()
        .position(|t| t.table == "events" && t.partition == "202412")
        .unwrap();
    let piece = m3.tables[at].piece.clone();
    let listed = target.files(&piece).await.unwrap();
    m3.tables[at].chain = Vec::new();
    for day in 1..=29 {
        let old = format!("pieces/events/202412/2026-01-{day:02}T0000Z");
        for path in listed.keys() {
            let bytes = target.get(path).await.unwrap().unwrap();
            let to = path.replacen(&piece, &old, 1);
            target.put(&to, bytes).await.unwrap();
        }
        m3.files.insert(old.clone(), m3.files[&piece].clone());
        m3.tables[at].chain.push(old);
    }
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

// Property (test `backup::failed_run_keeps_the_newest`; docs/spec/deploy.md#backup, retention step 1): the newest
// complete backup stays at the target until a newer one is complete. One backup 36 days old with no tag; the next run,
// which keeps no day before its own, expires first, then a piece of it is refused (its collection gets a wrong secret
// after the copy of `copy_changes`, so the `BACKUP` of `events` gets 403): the run fails, exit 1, and the old backup is at the target as it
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
        today_alone(t0 + 36 * day),
        Hooks::awaiting(
            Point::Listed("events"),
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

    let next = run(db.store(), &shared, today_alone(t0 + 36 * day + 60));
    let next = next.await.unwrap();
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

/// The ids of the complete backups at the target, oldest first.
pub(crate) async fn ids_at(target: &Target) -> Vec<String> {
    all_manifests(target)
        .await
        .into_iter()
        .map(|m| m.id)
        .collect()
}

// Property (`backup_has_no_keys`, docs/spec/security.md#secrets): no file at the target holds a byte of the S3 secret,
// the PostgreSQL copies decompressed included, and the copy of .env is the one of the install folder, which holds no
// line of the block (`deploy::config_env_writes_the_copy`). Source of truth: every file at the target, read back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_has_no_keys() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let mut p = plan(start());
    p.config.push(ConfigFile {
        name: "env",
        bytes: b"BIGBROTR_DATA=./data\n".to_vec(),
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
        if path.ends_with("/config/env") {
            assert_eq!(text, "BIGBROTR_DATA=./data\n");
        }
    }
    assert!(!serde_json::to_string(&doc).unwrap().contains(SECRET));
    clean(&target).await;
}

/// A run whose expiry leaves the backups of its own day alone, but those that stay for another reason than their age.
pub(crate) fn today_alone(at: i64) -> Run {
    Run {
        keep_days: Some(0),
        ..plan(at)
    }
}

// Property (hostile; docs/spec/deploy.md#unreadable-backup): a manifest that names a piece the target lost makes that
// partition a new base, so the backup passes. So does the next one when the newest BACKUP.json is cut: its document names
// that backup, `backup verify` proves the newest that reads and refuses the other by its name, and the expiry deletes no
// piece of its time or older, which it can name, but a newer one that no backup names. Once its days are over that backup
// goes as any: its folder and the pieces. Source of truth: the rows inserted here, RESTORE, and the listing of the target.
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
    let second = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    let events = second.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.bases, ["202412"], "{second:?}");
    let m2 = manifest(&target, &second.id).await;
    assert!(entry(&m2, "events", "202412").chain.is_empty());
    assert_eq!(
        restored(&db, &entry(&m2, "events", "202412").piece, "r_new").await,
        5
    );

    let path = format!("backups/{}/BACKUP.json", second.id);
    let cut = b"{\"format\":\"bigbrotr.back".to_vec();
    target.put(&path, cut).await.unwrap();
    // Two pieces that no manifest names: the backup that does not read can hold the older one. An id has the minute alone,
    // so each time here is a whole minute from the next.
    let stray = async |at: i64| {
        let id = id_of(&db, at).await;
        let file = format!("pieces/events/202412/{id}/.backup");
        target.put(&file, b"x".to_vec()).await.unwrap();
        file
    };
    let (older, newer) = (stray(t0 + 60).await, stray(t0 + 180).await);
    let there = async || -> BTreeSet<String> {
        let all = files(&target).await.into_iter();
        all.map(|(path, _)| path).collect()
    };
    let before = there().await;
    let third = run(db.store(), &target, plan(t0 + 240)).await.unwrap();
    let unread = Unreadable {
        id: second.id.clone(),
        bigbrotr: None,
    };
    assert_eq!(third.unreadable, std::slice::from_ref(&unread));
    let after = there().await;
    let gone: Vec<&String> = before.difference(&after).collect();
    assert_eq!((gone, after.contains(&older)), (vec![&newer], true));
    let v = super::verify::v();
    let e = verify::run(db.store(), &target, Some(&second.id), Scope::Next, &v).await;
    let e = e.unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let said = e.to_string();
    assert!(said.contains("is not a bigbrotr.backup/1 manifest"), "{e}");

    let last = run(db.store(), &target, today_alone(t0 + 86_400)).await;
    let last = last.unwrap();
    let gone = last.expiry_before.backups + last.expiry_after.backups;
    assert_eq!(gone, 3, "{last:?}");
    assert_eq!(last.unreadable, []);
    let left = there().await;
    let of_old = |path: &&String| path.contains(&second.id) || **path == older;
    assert_eq!(left.iter().find(of_old), None);
    clean(&target).await;
}

// Property (docs/spec/deploy.md#backup-changed): what a partition holds says whether it is copied, never a clock or a
// count. After a backup whose clock was a day ahead, a month that lost one event and got another one is copied, though its
// rows are as many and its parts older than that backup; the other month is not, though the delete gave its parts new
// names. A record restored on another host that takes the target over names the same pieces again. Source of truth: the
// times of the events, read from the record and from a restore of the pieces.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_by_content() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, NOV, 5, 0).await;
    insert(&db, DEC, 5, 0).await;
    let ahead = start() + 86_400;
    let first = run(db.store(), &target, plan(ahead)).await.unwrap();
    let names = async || -> Vec<String> {
        let names = db.clickhouse().query(
            "SELECT name FROM system.parts WHERE database = currentDatabase() AND table = 'events' AND active \
             AND partition_id = '202411' ORDER BY name",
        );
        names.fetch_all().await.unwrap()
    };
    let before = names().await;
    let gone = format!("DELETE FROM events WHERE created_at = {DEC}");
    db.clickhouse().query(&gone).execute().await.unwrap();
    insert(&db, DEC, 1, 100).await;
    // One part, so no merge changes it on the other host.
    let merge = "OPTIMIZE TABLE events PARTITION ID '202412' FINAL";
    db.clickhouse().query(merge).execute().await.unwrap();
    assert_eq!(rows(&db, "202412").await, 5);
    assert_ne!(names().await, before);

    let second = run(db.store(), &target, plan(ahead + 60)).await.unwrap();
    let of = |doc: &RunDoc| {
        let events = doc.tables.iter().find(|t| t.table == "events").unwrap();
        (events.bases.clone(), events.increments.clone())
    };
    assert_eq!(of(&second), (vec![], vec!["202412".to_owned()]));
    let (m1, m2) = (
        manifest(&target, &first.id).await,
        manifest(&target, &second.id).await,
    );
    let nov = entry(&m2, "events", "202411");
    assert_eq!(nov, entry(&m1, "events", "202411"));
    let dec = &entry(&m2, "events", "202412").piece;
    assert_eq!(restored(&db, dec, "r_dec").await, 5);
    let differ: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM (SELECT created_at FROM events WHERE _partition_id = '202412' \
             EXCEPT SELECT created_at FROM r_dec)",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(differ, 0);

    let other = TempDb::unmigrated().await;
    let doc = super::restore::onto(&other, &target, &second.id).await;
    assert!(doc.unwrap().ok);
    let over = Run {
        take_over: true,
        ..plan(ahead + 120)
    };
    let third = run(other.store(), &target, over).await.unwrap();
    assert_eq!(of(&third), (vec![], vec![]), "{third:?}");
    let m3 = manifest(&target, &third.id).await;
    assert_eq!(&entry(&m3, "events", "202412").piece, dec);
    clean(&target).await;
}

/// The paths of the files of `piece` at the target.
async fn files_of(target: &Target, piece: &str) -> Vec<String> {
    let files = target.files(piece).await.unwrap();
    files.into_keys().collect()
}

// Property (docs/spec/deploy.md#backup, "The files of a piece"): a month with no new row whose piece lost its folder, one
// data file or the end of one is copied whole by the next backup, with a warning, and the backup after that copies
// nothing of it; the listing alone finds it, so the plan of a restore of the backup before names the month and what its
// piece lacks, with exit 3 and nothing written. Another program's file beside the piece says nothing. Source of truth:
// what the test took away at the target, the rows inserted here, and ClickHouse's RESTORE of the new piece. Red: take
// the entry of a quiet partition again without a look at the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_piece_of_a_quiet_month() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, NOV, 40, 0).await;
    insert(&db, DEC, 3, 0).await;
    let mut at = start();
    let mut last = run(db.store(), &target, plan(at)).await.unwrap().id;
    let copied = |doc: &RunDoc| -> Vec<(String, Vec<String>, Vec<String>)> {
        doc.tables
            .iter()
            .filter(|t| ["events", "copy_changes"].contains(&t.table.as_str()))
            .filter(|t| !t.bases.is_empty() || !t.increments.is_empty())
            .map(|t| (t.table.clone(), t.bases.clone(), t.increments.clone()))
            .collect()
    };
    for (n, lost) in ["folder", "file", "end", "none"].into_iter().enumerate() {
        let piece = entry(&manifest(&target, &last).await, "events", "202411")
            .piece
            .clone();
        let sig = files_of(&target, &piece).await;
        let sig = sig
            .iter()
            .find(|f| f.contains("/data/") && f.ends_with(".bin"))
            .unwrap();
        match lost {
            "folder" => drop(target.remove(&piece).await.unwrap()),
            "file" => target.delete(sig).await.unwrap(),
            "end" => {
                let mut bytes = target.get(sig).await.unwrap().unwrap();
                bytes.truncate(bytes.len() - 7);
                target.put(sig, bytes).await.unwrap();
            }
            _ => target
                .put(&format!("{piece}/data/.DS_Store"), vec![1; 6_148])
                .await
                .unwrap(),
        }
        let new_host = TempDb::unmigrated().await;
        let shown = restore::plan(new_host.store(), &target, &last, None)
            .await
            .unwrap();
        let named: Vec<(&str, &str)> = shown
            .damaged
            .iter()
            .map(|d| (d.table.as_str(), d.partition.as_str()))
            .collect();
        at += 60;
        let doc = run(db.store(), &target, plan(at)).await.unwrap();
        if lost == "none" {
            assert_eq!((named, shown.ok), (vec![], true));
            assert_eq!(copied(&doc), []);
            break;
        }
        assert_eq!(
            (named, shown.ok),
            (vec![("events", "202411")], false),
            "{lost}"
        );
        assert!(
            shown.damaged[0].detail.contains(&piece),
            "{lost}: {shown:?}"
        );
        assert_eq!(
            copied(&doc),
            [("events".to_owned(), vec!["202411".to_owned()], vec![])],
            "{lost}"
        );
        let m = manifest(&target, &doc.id).await;
        let new = entry(&m, "events", "202411");
        assert!(
            new.chain.is_empty() && new.piece != piece,
            "{lost}: {new:?}"
        );
        assert_eq!(restored(&db, &new.piece, &format!("r_{n}")).await, 40);
        at += 60;
        let doc = run(db.store(), &target, plan(at)).await.unwrap();
        assert_eq!(copied(&doc), [], "{lost}");
        last = doc.id;
    }
    clean(&target).await;
}

/// The entries of `m` in a partition that `prune --before 2025-01` drops (`super::prune::M`).
fn pruned_entries(m: &Manifest) -> Vec<(&str, &str)> {
    m.tables
        .iter()
        .filter(|t| ["events", "copy_changes"].contains(&t.table.as_str()))
        .filter(|t| ["202411", "202412"].contains(&t.partition.as_str()))
        .map(|t| (t.table.as_str(), t.partition.as_str()))
        .collect()
}

/// Every file at the target under the pieces of the dropped partitions of `events` and `copy_changes`.
async fn pruned_pieces(target: &Target) -> Vec<String> {
    files(target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| {
            ["events", "copy_changes"].iter().any(|t| {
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
// (`prune_log`); the backup from before the prune still restores its month while it is kept; once it goes no file of a
// dropped partition is left. Race: a run killed between a piece and its manifest left a piece of a month that the
// prune then dropped; expiry removes it. Source of truth: the record of `prune::setup` (5 events at second 1,000 of
// 2024-11), the partitions that `prune --before 2025-01` drops, and the listing of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pruned_partition_leaves_the_manifest() {
    let (db, _, _) = super::prune::setup().await;
    let target = target(&db).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let m1 = manifest(&target, &first.id).await;
    let both = |table| [(table, "202411"), (table, "202412")];
    assert_eq!(
        pruned_entries(&m1),
        [both("copy_changes"), both("events")].concat()
    );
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

    let third = run(db.store(), &target, today_alone(t0 + 86_400)).await;
    let third = third.unwrap();
    let gone = third.expiry_before.backups + third.expiry_after.backups;
    assert_eq!(gone, 2, "{third:?}");
    let m3 = manifest(&target, &third.id).await;
    assert!(pruned_entries(&m3).is_empty(), "{m3:?}");
    assert_eq!(pruned_pieces(&target).await, Vec::<String>::new());
    clean(&target).await;
}

// Property (race, hostile): a backup and a prune are not one writer: each has its own lock, so a backup can run
// between the steps of a prune and at the same time as one, and partitions go while it copies. A backup between step
// 2 and step 3 passes and names what is active then: the events of the months, no copies of them, and the
// `running` row of `prune_log`. A backup started together with a prune and with an insert into a kept month passes
// too, and each piece of `events` that its manifest names holds its `rows`, the month of the insert too.
// After each prune ends, the next backup names no dropped partition and every piece of `events` it names restores
// to its `rows`. Source of truth: the steps of docs/spec/data.md#prune-restart (step 2 drops `copy_changes`,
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
    let at = Point::Listed("events");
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
    // `copy_changes` lost no partition: its four months stay named.
    assert_eq!(
        m2.tables
            .iter()
            .filter(|t| t.table == "copy_changes")
            .count(),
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

/// `rows` rows of `events` from the second `DEC + from`, in one part, with ids that no codec makes smaller: 32 bytes a
/// row at least.
pub(crate) async fn random_rows(db: &TempDb, rows: u64, from: u64) {
    let id = "toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32)";
    db.clickhouse()
        .query(&format!(
            "INSERT INTO events (kind, id, created_at) SELECT 1, {id}, {DEC} + number FROM numbers({from}, {rows})"
        ))
        .execute()
        .await
        .unwrap();
}

/// Every complete manifest at the target, oldest first.
pub(crate) async fn all_manifests(target: &Target) -> Vec<Manifest> {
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

// Property (`backup_expiry_keeps_bases`, docs/spec/deploy.md#backup): 40 simulated days of one
// backup a day, with rows each day into 2025-01, the month 2025-02 unchanged since day 0, and `prune --before 2025-01`
// on day 20, which drops 2024-11 and 2024-12. On day 36 and day 40 the target holds the backups of the last 35 days
// and each of them restores, partition by partition, to the rows of its manifest; the unchanged month keeps its one
// base piece of day 0 though the backup of day 0 is gone; no manifest after day 20 names a dropped partition. Once no
// kept manifest names the dropped partitions, after a run that keeps 20 days, no file of their pieces is left. Source of truth: the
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
        // its rows (#1957). Each record table takes the same path in the run; `copy_changes` keeps its rows of the setup.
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
    let short = Run {
        keep_days: Some(20),
        ..plan(t0 + 41 * 86_400)
    };
    let last = run(db.store(), &target, short).await.unwrap();
    assert!(pruned_entries(&manifest(&target, &last.id).await).is_empty());
    assert_eq!(pruned_pieces(&target).await, Vec::<String>::new());
    every_kept_backup_restores(&db, &target, &mut restores).await;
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
            "INSERT INTO rank SELECT {run}, number, unhex(repeat('0{n}', 32)), number, 0.625 - number / 4, 100 - number * 50, \
             number + 1, {run}, 77, 3, 2, 1, 1, 4 FROM numbers(2)",
            n = 1 + run % 2
        ));
    }
    for q in sql {
        db.clickhouse().query(&q).execute().await.unwrap();
    }
}
