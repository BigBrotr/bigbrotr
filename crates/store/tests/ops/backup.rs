//! `backup run` against the service s3 of compose.yaml and the engines (docs/spec/deploy.md#backup). Each test writes
//! under a folder of its own, named as its database, in one bucket. The named collection `bb_backup` is global to the
//! ClickHouse server, and the tests and gates that run at once share it: every test writes the same test values into it
//! (`KEY`, `SECRET`, the endpoint), and no test puts another content into it. A step that needs another content (a
//! wrong secret, a stale key) writes a collection of its own, `bb_backup_<its database>` (`Target::in_collection`), and
//! drops it at its end (`OwnCollection`). The truths: row counts written here, and partitions restored from the pieces
//! with ClickHouse's own `RESTORE`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::backup::list::Unreadable;
use bigbrotr_store::ops::backup::manifest::{KEEP_DAYS, Manifest};
use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::ops::backup::verify::{self, Scope};
use bigbrotr_store::ops::backup::{
    BackupCmd, ConfigFile, Point, Report, Run, RunDoc, run, run_with,
};
use bigbrotr_store::ops::page::Page;
use bigbrotr_store::ops::prune::{self, Action, History, Month};
use bigbrotr_store::ops::restore;
use bigbrotr_store::ops::{Checked, Facts, Hooks, OpsReport, Plan};
use bigbrotr_store::pg::rows::governor;
use bigbrotr_store::pg::rows::job::{self, State};
use bigbrotr_store::pg::rows::repeats::{self, Table};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};
use bytes::Bytes;
use http_body_util::Full;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

const BUCKET: &str = "bigbrotr-test";
/// The one key of the test S3 server (compose.yaml, `s3-identities`).
const KEY: &str = "bigbrotr-test";
pub(crate) const SECRET: &str = "bigbrotr-test-secret";

/// 2024-11-01 and 2024-12-01, UTC: two months of `events` and `presence_changes`.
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

    /// The target of `db` over a way that loses the requests `lost` (`a_bad_way`), and the requests of the test's process
    /// as they come. ClickHouse has a network of its own: `straight`, once the command has written the collection.
    pub(crate) async fn over_a_bad_way(
        &self,
        db: &TempDb,
        lost: &[(&str, &str)],
    ) -> (Target, Requests) {
        s3_up(db).await;
        let (way, asked) = a_bad_way(lost).await;
        let url = format!("s3://{BUCKET}/{}?endpoint=http://{way}", db.name());
        let target = Target::parse(&url, || Ok(credentials())).unwrap();
        (target.in_collection(&self.name), asked)
    }

    /// The address of the bucket, for ClickHouse alone.
    pub(crate) async fn straight(&self) {
        self.set(&format!("url = '{}/{BUCKET}/'", endpoint())).await;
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

// Property (docs/spec/deploy.md#backup, "A target that does not answer"): a target that goes away during a run ends the
// run, and does not hold it for the 83 min that ClickHouse tries by itself. The collection of the run gets an address
// that refuses the connection before the `BACKUP` of `events`, one partition of which chains on a base there: exit 1, and
// the error names the partition, the answer, the backup that is not complete and the command to go on with, with no byte
// of the secret. The backup before it is at the target byte for byte, and the next run takes the lock, chains on it and
// passes. Source of truth: the address set here, where nothing listens, the listing of the target, the rows inserted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_that_goes_away_ends_the_run() {
    let db = TempDb::new().await;
    let own = OwnCollection::new(&db);
    let target = own.target(&db, SECRET).await;
    insert(&db, DEC, 5, 0).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let base = entry(&manifest(&target, &first.id).await, "events", "202412")
        .piece
        .clone();
    let before = files(&target).await;

    insert(&db, DEC, 3, 100).await;
    let away = Hooks::awaiting(
        Point::Listed("events"),
        own.set("url = 'http://127.0.0.1:1/bigbrotr-test/'"),
    );
    let e = run_with(db.store(), &target, plan(t0 + 60), away)
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let Error::BackupFailed { detail, fix } = &e else {
        panic!("{e:?}")
    };
    let failed = id_of(&db, t0 + 60).await;
    for part in [
        "events/202412",
        "Connection refused",
        &format!("backup {failed} is not complete"),
    ] {
        assert!(detail.contains(part), "{part}: {detail}");
    }
    assert!(fix.contains("bigbrotr backup list"), "{fix}");
    assert!(!format!("{e:?}").contains(SECRET), "{e:?}");
    let after: BTreeMap<String, Vec<u8>> = files(&target).await.into_iter().collect();
    for (path, bytes) in &before {
        assert!(after.get(path) == Some(bytes), "{path}: gone or changed");
    }

    let next = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    let m = manifest(&target, &next.id).await;
    let events = entry(&m, "events", "202412");
    assert_eq!((events.rows, &events.chain), (8, &vec![base]));
    clean(&target).await;
}

/// The requests to the bucket in their order: `PUT /bucket/path`, and whether it was lost on its way.
pub(crate) type Requests = Arc<Mutex<Vec<(String, bool)>>>;

/// Those of `asked` that were lost.
pub(crate) fn lost(asked: &Requests) -> Vec<String> {
    let asked = asked.lock().unwrap();
    let lost = asked.iter().filter(|(_, lost)| *lost);
    lost.map(|(what, _)| what.clone()).collect()
}

/// A way to the test S3 that loses the first request of each entry of `lost`, a method and a text of the address: the
/// first entry is answered with 503, the next gets no answer, and so on. Its address, and the requests as they come.
async fn a_bad_way(lost: &[(&str, &str)]) -> (std::net::SocketAddr, Requests) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let bucket = endpoint().trim_start_matches("http://").to_owned();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let owned = |(method, text): &(&str, &str)| (format!("{method} "), (*text).to_owned());
    let mut lost: Vec<_> = lost.iter().map(owned).enumerate().collect();
    tokio::spawn(async move {
        // one after the other: a run asks for one thing at a time, and the order is part of what is asked
        while let Ok((mut client, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let Ok(byte) = client.read_u8().await else {
                    break;
                };
                head.push(byte);
            }
            let Ok(text) = std::str::from_utf8(&head) else {
                continue;
            };
            let Some((line, fields)) = text.split_once("\r\n") else {
                continue;
            };
            let what = line.split(['?', ' ']).take(2).collect::<Vec<_>>().join(" ");
            let length = fields.lines().filter_map(|l| l.split_once(':'));
            let length = length.filter(|(name, _)| name.eq_ignore_ascii_case("content-length"));
            let length = length
                .map(|(_, n)| n.trim().parse().unwrap())
                .next()
                .unwrap_or(0);
            let mut body = vec![0; length];
            client.read_exact(&mut body).await.unwrap();
            let falls = lost.iter().position(|(_, (method, text))| {
                line.starts_with(method.as_str()) && line.contains(text.as_str())
            });
            seen.lock().unwrap().push((what, falls.is_some()));
            if let Some(falls) = falls {
                if lost.remove(falls).0 % 2 == 0 {
                    let busy =
                        "HTTP/1.1 503 Slow Down\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                    client.write_all(busy.as_bytes()).await.unwrap();
                }
                continue;
            }
            let mut server = tokio::net::TcpStream::connect(&bucket).await.unwrap();
            let head = format!("{line}\r\nconnection: close\r\n{fields}");
            server.write_all(head.as_bytes()).await.unwrap();
            server.write_all(&body).await.unwrap();
            tokio::io::copy(&mut server, &mut client).await.unwrap();
        }
    });
    (at, asked)
}

// Property (docs/spec/deploy.md#backup, "A target that does not answer"): a bucket that loses one request in the middle of
// a run does not end the run, and what the bucket has taken is not sent again. Three requests are lost, by 503 or with no
// answer: a file of PostgreSQL, the list of the first piece, and the manifest. Source of truth: the requests as the way
// to the bucket saw them, and the backup, which restores to the rows inserted here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_that_loses_a_request_ends_no_run() {
    let db = TempDb::new().await;
    let bucket = target(&db).await;
    bucket
        .write_collection(db.store().clickhouse())
        .await
        .unwrap();
    insert(&db, DEC, 5, 0).await;
    let own = OwnCollection::new(&db);
    let of_the_run = [
        ("PUT", "/postgres/job.copy.zst"),
        ("GET", "pieces%2Fpresence_changes"),
        ("PUT", "/BACKUP.json"),
    ];
    let (through, asked) = own.over_a_bad_way(&db, &of_the_run).await;
    let straight = Hooks::awaiting(Point::Listed("presence_changes"), own.straight());
    let doc = run_with(db.store(), &through, plan(start()), straight)
        .await
        .unwrap();
    restores_to_its_rows(&db, &manifest(&bucket, &doc.id).await, "lost").await;

    assert_eq!(lost(&asked).len(), 3, "{asked:?}");
    let asked = asked.lock().unwrap().clone();
    let sent = asked
        .iter()
        .filter(|(what, lost)| what.starts_with("PUT ") && !lost);
    let mut sent: Vec<&str> = sent.map(|(what, _)| &**what).collect();
    let all = sent.len();
    sent.sort_unstable();
    sent.dedup();
    assert_eq!(sent.len(), all, "{asked:?}");
    clean(&bucket).await;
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
        keep_days: Some(KEEP_DAYS),
        take_over: false,
        lock_wait: Duration::from_secs(5),
        daily: false,
        // Half a minute at a target that is away, not the ten minutes of a command.
        s3_tries: 12,
    }
}

pub(crate) async fn insert(db: &TempDb, month: u64, n: u64, from: u64) {
    insert_into(db, &["events", "presence_changes"], month, n, from).await;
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

// backup::new_base_after_compaction. Property: a partition that maintain compacted since the copy that the newest
// complete backup names is copied whole, with no base, also when that backup already had a chain, so no later backup
// needs the pieces from before the compaction, and also when a clock that went back dates the compaction before that
// copy; the partitions that were not are named again; the backup after it chains on the new base; 36 days later no piece
// from before the compaction is at the target. Source of truth:
// docs/spec/deploy.md#backup ("Why a new base after a compaction"), and the rows inserted here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_base_after_compaction() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, NOV, 5, 0).await;
    insert(&db, DEC, 5, 0).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    insert(&db, DEC, 1, 100).await;
    let compacted = |at: i64| {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(at).unwrap());
        repeats::reset(db.postgres(), Table::Events, 202_412, 0, None, at)
    };
    compacted(t0 + 30).await.unwrap();
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    insert(&db, DEC, 1, 200).await;
    let third = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    let of = |doc: &RunDoc| {
        let events = doc.tables.iter().find(|t| t.table == "events").unwrap();
        (events.bases.clone(), events.increments.clone())
    };
    let dec = || vec!["202412".to_owned()];
    assert_eq!(of(&second), (dec(), vec![]));
    assert_eq!(of(&third), (vec![], dec()));

    compacted(t0 + 100).await.unwrap();
    insert(&db, DEC, 1, 300).await;
    let fourth = run(db.store(), &target, plan(t0 + 240)).await.unwrap();
    assert_eq!(of(&fourth), (dec(), vec![]));
    let m4 = manifest(&target, &fourth.id).await;
    let base = entry(&m4, "events", "202412");
    assert!(base.chain.is_empty() && base.rows == 8, "{base:?}");
    assert_eq!(restored(&db, &base.piece, "r_dec").await, 8);

    insert(&db, DEC, 1, 400).await;
    let fifth = run(db.store(), &target, plan(t0 + 300)).await.unwrap();
    assert_eq!(of(&fifth), (vec![], dec()));
    let m5 = manifest(&target, &fifth.id).await;
    let chain = &entry(&m5, "events", "202412").chain;
    assert_eq!(chain, std::slice::from_ref(&base.piece));

    let last = run(db.store(), &target, today_alone(t0 + 36 * 86_400))
        .await
        .unwrap();
    let kept = entry(&manifest(&target, &last.id).await, "events", "202412")
        .piece
        .clone();
    assert_eq!(restored(&db, &kept, "r_dec_last").await, 9);
    let pieces: Vec<String> = files(&target)
        .await
        .into_iter()
        .map(|(path, _)| path)
        .filter(|path| path.contains("pieces/events/202412/"))
        .collect();
    assert!(!pieces.is_empty());
    for old in [&first.id, &second.id, &third.id] {
        assert!(
            !pieces.iter().any(|path| path.contains(old)),
            "{old}: {pieces:?}"
        );
    }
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
    // The piece written here is at the target with no word of whose it is.
    let over = Run {
        take_over: true,
        ..plan(t0 + 60)
    };
    let next = run(db.store(), &target, over).await.unwrap();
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
            "BACKUP TABLE presence_changes PARTITION ID '202412' TO S3(bb_backup, '{}/pieces/presence_changes/202412/{killed}')",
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

// Property (test `backup::failed_run_keeps_the_newest`; docs/spec/deploy.md#backup, retention step 1): the newest
// complete backup stays at the target until a newer one is complete. One backup 36 days old with no tag; the next run,
// which keeps no day before its own, expires first, then a piece of it is refused (its collection gets a wrong secret
// after the copy of `presence_changes`, so the `BACKUP` of `events` gets 403): the run fails, exit 1, and the old backup is at the target as it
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

/// Writes the row of a collect that ticks now, with a live that is `late` or in time.
async fn live_is_late(db: &TempDb, late: bool) {
    let stages = serde_json::json!({ "store": { "gives_way": late.then_some("may_start") } });
    let row = governor::Governor {
        at: SystemTime::now(),
        credit: 0,
        cap: 1,
        live: governor::Live::Reading,
        bulk: governor::Bulk::MayStart,
        guard: governor::Guard::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 0,
        wanted: 0,
        reason: "test".to_owned(),
        stages,
    };
    governor::upsert(db.postgres(), &row).await.unwrap();
}

// Property: between two pieces a backup waits while live is late, and goes on and ends whole once the row of collect says
// that live is in time. Source of truth: docs/spec/flow.md#jobs-wait, the `governor` row written here, the files of the
// target, and the rows of the manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_waits_for_live_between_two_pieces() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 5, 0).await;
    let _collect = db.store().collect_lock().await.unwrap();
    live_is_late(&db, true).await;
    let (listed, at_the_events) = tokio::sync::oneshot::channel();
    let reached = Hooks::awaiting(Point::Listed("events"), async {
        listed.send(()).unwrap();
    });
    let copy = run_with(db.store(), &target, plan(start()), reached);
    let of_events = async || {
        let all = files(&target).await;
        let of = |path: &str| path.starts_with("pieces/events/");
        all.iter().filter(|(path, _)| of(path)).count()
    };
    let live = async {
        at_the_events.await.unwrap();
        for _ in 0..20 {
            live_is_late(&db, true).await;
            assert_eq!(of_events().await, 0);
        }
        live_is_late(&db, false).await;
    };
    let (done, ()) = tokio::join!(copy, live);
    let m = manifest(&target, &done.unwrap().id).await;
    assert_eq!(entry(&m, "events", "202412").rows, 5);
    assert!(of_events().await > 0);
    clean(&target).await;
}

// Property: `backup run` by hand that waits for a late live says so, once, before it waits, and ends whole when live is in
// time; with a live in time it says nothing. Source of truth: docs/spec/cli.md#backup, the `governor` row written here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_by_hand_says_that_it_waits() {
    for late in [true, false] {
        let db = TempDb::new().await;
        let target = target(&db).await;
        insert(&db, DEC, 5, 0).await;
        let (facts, copies) = binary_facts(&db);
        let _collect = db.store().collect_lock().await.unwrap();
        live_is_late(&db, late).await;
        let (said, mut hears) = tokio::sync::mpsc::unbounded_channel();
        let mut says = move |plan: &Plan| {
            assert!(matches!(plan, Plan::AfterLive), "{plan:?}");
            said.send(()).unwrap();
        };
        let run = backup_run(&facts).run(db.store(), &mut says);
        let live = async {
            if late {
                hears.recv().await.unwrap();
                live_is_late(&db, false).await;
            }
        };
        let (done, ()) = tokio::join!(run, live);
        assert!(matches!(done.unwrap(), Report::Run(_)));
        assert!(
            hears.try_recv().is_err(),
            "{late}: said twice, or with no wait"
        );
        std::fs::remove_dir_all(copies).unwrap();
        clean(&target).await;
    }
}

/// The hooks of a run that waits for the next minute: the wait takes no time, after `then`.
fn no_wait<'a>(then: impl Future<Output = ()> + Send + 'a) -> Hooks<'a, Point> {
    Hooks {
        bound: Some(Duration::ZERO),
        ..Hooks::awaiting(Point::NextMinute, then)
    }
}

/// The ids of the complete backups at the target, oldest first.
pub(crate) async fn ids_at(target: &Target) -> Vec<String> {
    all_manifests(target)
        .await
        .into_iter()
        .map(|m| m.id)
        .collect()
}

/// The `state` and the `id` of the `job` row of the last backup.
async fn last_job(db: &TempDb) -> (String, Option<String>) {
    let last =
        "SELECT state, args ->> 'id' FROM job WHERE name = 'backup' ORDER BY id DESC LIMIT 1";
    let row = db.postgres().query_one(last, &[]).await.unwrap();
    (row.get(0), row.get(1))
}

// Property (docs/spec/cli.md#backup): a run that finds a backup of its minute at the target waits for the next minute
// and makes its backup with that id: here of the day after. While it waits it holds the job lock and has touched nothing at the target, and another run is told which
// backup it waits for. The backup of the minute before stays as it was. Source of truth: the clock given here, one
// minute before the end of a day, and the files of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_backup_in_one_minute() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let midnight = (start() / 86_400 + 1) * 86_400;
    let t0 = midnight - 60;
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let before = files(&target).await;
    let next = id_of(&db, midnight).await;

    let other = super::another_store(&db).await;
    let waits = async {
        assert_eq!(files(&target).await, before);
        assert_eq!(last_job(&db).await, ("running".into(), Some(next.clone())));
        let mut short = plan(t0 + 41);
        short.lock_wait = Duration::from_secs(1);
        let busy = run(&other, &target, short).await.unwrap_err().to_string();
        let holder = format!("backup run holds the job lock backup (backup {next}, started");
        assert!(busy.contains(&holder), "{busy}");
    };
    let mut second = plan(t0 + 40);
    second.tag = Some("before-change".into());
    let second = run_with(db.store(), &target, second, no_wait(waits))
        .await
        .unwrap();
    assert_eq!(second.id, next);
    assert_eq!(ids_at(&target).await, [&*first.id, &*next]);
    let m = manifest(&target, &next).await;
    assert_eq!(m.tag.as_deref(), Some("before-change"));
    assert_eq!(last_job(&db).await, ("done".into(), Some(next.clone())));
    let after: BTreeMap<String, Vec<u8>> = files(&target).await.into_iter().collect();
    for (path, bytes) in before.iter().filter(|(p, _)| p.contains(&first.id)) {
        assert!(after.get(path) == Some(bytes), "{path}: gone or changed");
    }
    clean(&target).await;
}

// Property: a run waits for one minute alone. When the target has a backup of that one too, which another installation
// wrote there in the wait, the run ends with exit 1 and writes nothing. Source of truth: the manifest put here in the
// wait, and the files of the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_minute_is_taken_too() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let t0 = start() / 60 * 60;
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let next = id_of(&db, t0 + 60).await;
    let mut theirs = manifest(&target, &first.id).await;
    theirs.id.clone_from(&next);
    let theirs = serde_json::to_vec(&theirs).unwrap();
    let path = format!("backups/{next}/BACKUP.json");
    let waits = async { target.put(&path, theirs.clone()).await.unwrap() };
    let before = files(&target).await;
    let e = run_with(db.store(), &target, plan(t0 + 40), no_wait(waits))
        .await
        .unwrap_err();
    assert_eq!(e.exit_code(), 1, "{e}");
    let says = format!("backup {next} exists at the target: one backup per minute");
    assert!(e.to_string().contains(&says), "{e}");
    assert_eq!(last_job(&db).await, ("failed".into(), Some(next)));
    let after = files(&target).await.into_iter().filter(|f| f.0 != path);
    assert_eq!(after.collect::<Vec<_>>(), before);
    clean(&target).await;
}

// Property: a run that got the job lock after its minute, and finds a backup of that minute, starts at once with the
// minute that the clock has then. Source of truth: the clock given here, one second before the next minute, and the
// lock that the test holds until another run has waited one second for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lock_comes_after_the_minute() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let t0 = start() / 60 * 60;
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let pg = db.postgres();
    let lock = "SELECT pg_advisory_lock(hashtext('backup'))";
    pg.execute(lock, &[]).await.unwrap();
    let mut late = plan(t0 + 59);
    late.lock_wait = Duration::from_secs(120);
    let late = run_with(
        db.store(),
        &target,
        late,
        no_wait(async { panic!("the minute of now is free") }),
    );
    let other = super::another_store(&db).await;
    let release = async {
        let mut short = plan(t0 + 59);
        short.lock_wait = Duration::from_millis(1_500);
        run(&other, &target, short).await.unwrap_err();
        let unlock = "SELECT pg_advisory_unlock(hashtext('backup'))";
        pg.execute(unlock, &[]).await.unwrap();
    };
    let (late, ()) = tokio::join!(late, release);
    let late = late.unwrap();
    assert_eq!(ids_at(&target).await, [&*first.id, &*late.id]);
    assert_eq!(last_job(&db).await, ("done".into(), Some(late.id)));
    clean(&target).await;
}

// Property: a run whose target stops to answer before the first write says nothing of the backup of its minute, which
// another run made whole. Source of truth: the answers given here, the owner of the target, the manifest of that backup
// and then 503.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_lost_before_the_first_write() {
    use std::io::Write as _;

    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let t0 = start() / 60 * 60;
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let path = format!("backups/{}/BACKUP.json", first.id);
    let whole = target.get(&path).await.unwrap().unwrap();
    let owner = target.get("INSTALLATION.json").await.unwrap().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let answers = std::thread::spawn(move || {
        for (status, body) in [
            ("200 OK", owner),
            ("200 OK", whole),
            ("503 Service Unavailable", Vec::new()),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut asked = Vec::new();
            while !asked.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                asked.push(byte[0]);
            }
            let length = body.len();
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
            );
            stream
                .write_all(&[head.as_bytes(), &body].concat())
                .unwrap();
        }
    });
    let url = format!("s3://{BUCKET}/x?endpoint={endpoint}");
    let lost = Target::parse(&url, || Ok(credentials())).unwrap();
    let e = run(db.store(), &lost, plan(t0 + 20)).await.unwrap_err();
    answers.join().unwrap();
    let text = e.to_string();
    assert!(text.contains(&format!("read {path}")), "{text}");
    assert!(!text.contains("is not complete"), "{text}");
    clean(&target).await;
}

// Property: a run whose copy of PostgreSQL fails in the middle ends its `job` row as failed, with the reason that the
// command says, and the next run makes its backup. Two tables that no copy takes, after the other tables in the order of
// the names: PostgreSQL refuses the first, which leaves the transaction broken, and the run refuses the second. Source
// of truth: the tables made here, and the `job` row as `status backup` reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_copy_of_postgres_ends_its_run() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let t0 = start();
    let status = Coordination::connect(&db.postgres_url()).await.unwrap();
    for (n, table, why) in [
        (
            0,
            "zz (n int) PARTITION BY RANGE (n)",
            "cannot copy from partitioned table",
        ),
        (1, "\"zz/\" (n int)", "has a name no file can take"),
    ] {
        let make = format!("CREATE TABLE {table}");
        db.postgres().batch_execute(&make).await.unwrap();
        let at = t0 + n * 120;
        let e = run(db.store(), &target, plan(at)).await.unwrap_err();
        assert_eq!(e.exit_code(), 1, "{e}");
        assert!(e.to_string().contains(why), "{e}");
        let b = status.backup_status(SystemTime::now()).await.unwrap();
        let last = &b.runs[0];
        let failed = id_of(&db, at).await;
        assert_eq!(
            (last.state, last.id.as_deref()),
            (State::Failed, Some(&*failed))
        );
        assert!(
            last.error.as_deref().unwrap().contains(why),
            "{:?}",
            last.error
        );

        let name = table.split(" (").next().unwrap();
        let drop = format!("DROP TABLE {name}");
        db.postgres().batch_execute(&drop).await.unwrap();
        let next = run(db.store(), &target, plan(at + 60)).await.unwrap();
        assert_eq!(next.expiry_before.incomplete, 1, "{next:?}");
    }
    clean(&target).await;
}

// Property: a run that is dropped while it waits, as Ctrl-C drops it, leaves the target as it was and no lock: the next
// run takes the lock, ends the row of the stopped one and makes its backup. Source of truth: the files of the target
// and the `job` rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_stopped_in_its_wait() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let t0 = start() / 60 * 60;
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let before = files(&target).await;
    let (at_wait, waits) = tokio::sync::oneshot::channel();
    let hooks = no_wait(async {
        at_wait.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let stop = async { waits.await.unwrap() };
    let work = run_with(db.store(), &target, plan(t0 + 40), hooks);
    let ended = bigbrotr_store::interrupt::until(stop, Box::pin(work)).await;
    assert!(ended.is_none(), "{ended:?}");
    assert_eq!(files(&target).await, before);

    let next = run(db.store(), &target, plan(t0 + 120)).await.unwrap();
    assert_eq!(ids_at(&target).await, [&*first.id, &*next.id]);
    let states = db
        .postgres()
        .query_one(
            "SELECT array_agg(state ORDER BY id) FROM job WHERE name = 'backup'",
            &[],
        )
        .await
        .unwrap()
        .get::<_, Vec<String>>(0);
    assert_eq!(states, ["done", "failed", "done"]);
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
    assert_eq!(
        last_refusal(&db).await,
        refusals.last().map(Error::to_string)
    );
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

// Property (docs/spec/deploy.md#unreadable-backup): at a target where no manifest reads, because another build made every
// backup there, the last one stays until a new one is complete. Two backups of two days, 36 days old, whose manifests have
// no `number`: a run that keeps no day before its own and fails after its expiry leaves the folder of the last one and each piece as they were, and the
// one before it goes. The run that passes then copies the month whole and removes the rest. Source of truth: the bytes of
// each file at the target before and after the runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_run_keeps_the_last_that_does_not_read() {
    let db = TempDb::new().await;
    let shared = target(&db).await;
    let own = OwnCollection::new(&db);
    let refused = own.target(&db, SECRET).await;
    let t0 = start();
    let mut ids = Vec::new();
    for (n, at) in [(0, t0), (100, t0 + 86_400)] {
        insert(&db, DEC, 5, n).await;
        ids.push(run(db.store(), &shared, plan(at)).await.unwrap().id);
    }
    for id in &ids {
        let path = format!("backups/{id}/BACKUP.json");
        let of = shared.get(&path).await.unwrap().unwrap();
        let mut of: serde_json::Value = serde_json::from_slice(&of).unwrap();
        of.as_object_mut().unwrap().remove("number").unwrap();
        let of = serde_json::to_vec(&of).unwrap();
        shared.put(&path, of).await.unwrap();
    }
    let first = format!("backups/{}/", ids[0]);
    let before = files(&shared).await;

    let later = t0 + 36 * 86_400;
    let wrong = Hooks::awaiting(
        Point::Listed("events"),
        own.set("secret_access_key = 'wrong'"),
    );
    let e = run_with(db.store(), &refused, today_alone(later), wrong).await;
    assert!(e.unwrap_err().to_string().contains("ACCESS_DENIED"));
    let after: BTreeMap<String, Vec<u8>> = files(&shared).await.into_iter().collect();
    for (path, bytes) in &before {
        let there = after.get(path) == Some(bytes);
        assert_eq!(there, !path.starts_with(&first), "{path}");
    }

    let next = run(db.store(), &shared, today_alone(later + 60)).await;
    let next = next.unwrap();
    assert_eq!(
        (next.expiry_before.backups, next.expiry_after.backups),
        (0, 1)
    );
    let m = manifest(&shared, &next.id).await;
    let dec = entry(&m, "events", "202412");
    assert_eq!((m.number, dec.rows, dec.chain.len()), (1, 10, 0));
    let left = files(&shared).await;
    let of_old = |path: &str| ids.iter().any(|id| path.contains(id.as_str()));
    assert!(!left.iter().any(|(path, _)| of_old(path)), "{left:?}");
    clean(&shared).await;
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
            .filter(|t| ["events", "presence_changes"].contains(&t.table.as_str()))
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

// Property (restricted): the SQL users of the roles cannot back up: `collect` and `census` get ACCESS_DENIED from
// ClickHouse at the named collection, before any write at the target. Source of truth: the grants of access.sql,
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
    let (ch, client) = (db.clickhouse(), db.store().clickhouse());

    // a. No collection yet: the write creates it, with the three keys, and a BACKUP through it passes.
    assert_eq!(own.keys().await, None);
    right.write_collection(client).await.unwrap();
    assert_eq!(own.keys().await, Some(three_keys()));
    backup_through(&db, &right, 0).await.unwrap();

    // b. Stale keys, one of them not UTF-8, and `a.b` beside `a`, which ClickHouse deletes only before `a`: the write
    // deletes them.
    own.set(r"region = 'x', `my-key` = 'y', `\xFF` = 'z', `a` = '1', `a.b` = '2'")
        .await;
    assert_eq!(own.keys().await.unwrap().len(), 8);
    right.write_collection(client).await.unwrap();
    assert_eq!(own.keys().await, Some(three_keys()));

    // c. Two writers at once, each deleting the same stale key: the one that loses reads the keys again and passes.
    for round in 0..20 {
        own.set("region = 'x'").await;
        let (one, two) = tokio::join!(
            right.write_collection(client),
            right.write_collection(client)
        );
        one.unwrap();
        two.unwrap();
        assert_eq!(own.keys().await, Some(three_keys()), "round {round}");
    }

    // d. A wrong secret: ClickHouse takes it, and the next BACKUP gets 403 from the target. Code 499 (S3_ERROR) with
    // the type ACCESS_DENIED, never `(ACCESS_DENIED)`, code 497, a missing grant. The binary's own client is refused
    // too: there a `backup run` with this secret ends, exit 1.
    let wrong = own.target(&db, "wrong-secret").await;
    wrong.write_collection(client).await.unwrap();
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
    right.write_collection(client).await.unwrap();
    backup_through(&db, &right, 2).await.unwrap();

    // f. A key that no ALTER removes: `url[0]` beside `url`. The write fails after its second try, exit 1, and names
    // the DROP that repairs it.
    let since: String = ch
        .query("SELECT toString(now64(6))")
        .fetch_one()
        .await
        .unwrap();
    own.set("`url[0]` = 'x'").await;
    let e = right.write_collection(client).await.unwrap_err();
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
    // The probes of this test are at the target, with no word of whose they are.
    let over = Run {
        take_over: true,
        ..plan(start())
    };
    run(db.store(), &shared, over).await.unwrap();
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
    target
        .write_collection(db.store().clickhouse())
        .await
        .unwrap();

    // a.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let writes = async {
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            target
                .write_collection(db.store().clickhouse())
                .await
                .unwrap();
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
            target
                .write_collection(db.store().clickhouse())
                .await
                .unwrap();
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
        .filter(|t| ["events", "presence_changes"].contains(&t.table.as_str()))
        .filter(|t| ["202411", "202412"].contains(&t.partition.as_str()))
        .map(|t| (t.table.as_str(), t.partition.as_str()))
        .collect()
}

/// Every file at the target under the pieces of the dropped partitions of `events` and `presence_changes`.
async fn pruned_pieces(target: &Target) -> Vec<String> {
    files(target)
        .await
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| {
            ["events", "presence_changes"].iter().any(|t| {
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
        [both("presence_changes"), both("events")].concat()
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
// to its `rows`. Source of truth: the steps of docs/spec/data.md#prune-restart (step 2 drops `presence_changes`,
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
    // `presence_changes` lost no partition: its four months stay named.
    assert_eq!(
        m2.tables
            .iter()
            .filter(|t| t.table == "presence_changes")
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

async fn copies_do(db: &TempDb, query: &str) {
    db.clickhouse().query(query).execute().await.unwrap();
}

async fn copies(db: &TempDb, partition: &str) -> u64 {
    db.clickhouse()
        .query(&format!(
            "SELECT count() FROM presence_changes WHERE _partition_id = '{partition}'"
        ))
        .fetch_one()
        .await
        .unwrap()
}

// Property (docs/spec/deploy.md#backup: `rows` is the count of the piece; race): rows that leave a partition after
// the `count()` of its table and before its `BACKUP` are not in `rows`. A merge of repeat rows (`OPTIMIZE ... FINAL`,
// as maintain runs it) and a lightweight `DELETE` (as `prune` runs it on `presence_changes`) run at that point of a base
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
    let at = Point::Listed("presence_changes");
    let first = run_with(
        &other,
        &target,
        plan(t0),
        Hooks::awaiting(at, async {
            assert_eq!(copies(&db, "202411").await, 10);
            copies_do(
                &db,
                "OPTIMIZE TABLE presence_changes PARTITION ID '202411' FINAL",
            )
            .await;
            copies_do(
                &db,
                &format!("DELETE FROM presence_changes WHERE created_at >= {DEC}"),
            )
            .await;
        }),
    )
    .await
    .unwrap();
    let m1 = manifest(&target, &first.id).await;
    assert_eq!(entry(&m1, "presence_changes", "202411").rows, 5, "{m1:?}");
    assert_eq!(entry(&m1, "presence_changes", "202412").rows, 0, "{m1:?}");
    assert_eq!(entry(&m1, "events", "202412").rows, 4, "{m1:?}");
    assert_eq!(rows(&db, "202412").await, 4);
    restores_to_its_rows(&db, &m1, "a").await;

    insert(&db, DEC, 4, 100).await;
    let second = run_with(
        &other,
        &target,
        plan(t0 + 60),
        Hooks::awaiting(at, async {
            assert_eq!(copies(&db, "202412").await, 4);
            copies_do(
                &db,
                &format!("DELETE FROM presence_changes WHERE created_at = {DEC} + 100"),
            )
            .await;
        }),
    )
    .await
    .unwrap();
    let m2 = manifest(&target, &second.id).await;
    let dec = entry(&m2, "presence_changes", "202412");
    assert_eq!((dec.rows, dec.chain.len()), (3, 1), "{dec:?}");
    // 202411 was not copied again: the entry of the first manifest, with the rows of its piece.
    assert_eq!(
        entry(&m2, "presence_changes", "202411"),
        entry(&m1, "presence_changes", "202411")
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
    let at = Point::Copied("presence_changes");
    let first = run_with(
        &other,
        &target,
        plan(t0),
        Hooks::awaiting(at, async {
            copies_do(
                &db,
                &format!("DELETE FROM presence_changes WHERE created_at >= {DEC} + 2"),
            )
            .await;
        }),
    )
    .await
    .unwrap();
    assert_eq!(copies(&db, "202412").await, 2);
    let m1 = manifest(&target, &first.id).await;
    let dec = entry(&m1, "presence_changes", "202412");
    assert_eq!(dec.rows, 6, "{dec:?}");
    assert_eq!(
        restored_of(&db, "presence_changes", &dec.piece, "r_first").await,
        6
    );

    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let m2 = manifest(&target, &second.id).await;
    let dec = entry(&m2, "presence_changes", "202412");
    assert_eq!((dec.rows, dec.chain.len()), (2, 1), "{dec:?}");
    assert_eq!(
        restored_of(&db, "presence_changes", &dec.piece, "r_second").await,
        2
    );
    clean(&target).await;
}

/// `rows` rows of `events` from the second `DEC + from`, in one part, with ids that no codec makes smaller: 32 bytes a
/// row at least.
pub(crate) async fn random_rows(db: &TempDb, rows: u64, from: u64) {
    let id = "toFixedString(concat(sipHash128(number), sipHash128(number, 1)), 32)";
    db.clickhouse()
        .query(&format!(
            "INSERT INTO events (id, created_at) SELECT {id}, {DEC} + number FROM numbers({from}, {rows})"
        ))
        .execute()
        .await
        .unwrap();
}

/// The statements `kind` of `db` that ended, and the bytes that they read from S3, by the log of the engine.
async fn read_from_s3(db: &TempDb, kind: &str, least: usize) -> (usize, u64) {
    let bytes: Vec<u64> = db
        .query_log(
            &format!(
                "SELECT ProfileEvents['ReadBufferFromS3Bytes'] FROM system.query_log \
                 WHERE current_database = ? AND query_kind = '{kind}' AND type = 'QueryFinish'"
            ),
            least,
        )
        .await;
    (bytes.len(), bytes.iter().sum())
}

// backup::count_without_restore. Property: a daily run of a month to which a tenth was added writes the new part alone
// and reads less than twice of that from the target, the reads of ClickHouse and of the command together; it sends no
// `RESTORE`. The rows of its manifest are those that a restore of the piece gives. Sources of truth: the log of the
// engine (the bytes that each statement read from S3), the sizes of the files at the target that the command reads (the
// list of files of each new piece, and each manifest at its three reads), the rows inserted here and ClickHouse's
// RESTORE, which is also the proof that the log counts such reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn count_without_restore() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let stop = format!("SYSTEM STOP MERGES {}.events", db.name());
    db.clickhouse().query(&stop).execute().await.unwrap();
    random_rows(&db, 200_000, 0).await;
    let t0 = start();
    let first = run(db.store(), &target, plan(t0)).await.unwrap();
    let (copies, before) = read_from_s3(&db, "Backup", 2).await;
    random_rows(&db, 20_000, 200_000).await;
    let second = run(db.store(), &target, plan(t0 + 60)).await.unwrap();
    let events = second.tables.iter().find(|t| t.table == "events").unwrap();
    assert_eq!(events.increments, ["202412"], "{second:?}");
    let (all, after) = read_from_s3(&db, "Backup", copies + 1).await;
    assert_eq!(all, copies + 1);

    let m = manifest(&target, &second.id).await;
    let of_command: usize = files(&target)
        .await
        .iter()
        .map(|(path, bytes)| match path {
            p if p.ends_with(&format!("/{}/.backup", second.id)) => bytes.len(),
            p if p.ends_with("/BACKUP.json") => 3 * bytes.len(),
            _ => 0,
        })
        .sum();
    let (read, wrote) = (
        after - before + u64::try_from(of_command).unwrap(),
        second.bytes_written,
    );
    assert!(wrote > 20_000 * 32, "{second:?}");
    assert!(wrote * 5 < first.bytes_written, "{first:?} {second:?}");
    assert!(read < 2 * wrote, "read {read}, wrote {wrote}");
    assert_eq!(read_from_s3(&db, "Restore", 0).await, (0, 0));
    assert_eq!(entry(&m, "events", "202412").rows, 220_000);
    restores_to_its_rows(&db, &m, "c").await;
    let (_, restored) = read_from_s3(&db, "Restore", 1).await;
    assert!(restored > 220_000 * 32, "{restored}");
    clean(&target).await;
}

// backup::hidden_rows_are_counted. Property: the rows that a lightweight `DELETE` hides are not in `rows`: of a part that
// lost some of them, of one that lost all, and of one that no delete touched, in a base and in an increment on it; also
// after the merge that takes them off the disk. Sources of truth: the rows inserted and deleted here, `system.parts` for
// the state of the parts, and ClickHouse's RESTORE of each piece.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_rows_are_counted() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    let ch = db.clickhouse();
    let events = async |sql: String| ch.query(&sql).execute().await.unwrap();
    // A `DELETE` is a mutation, which stopped merges would hold back: the parts stay apart by this setting.
    events("ALTER TABLE events MODIFY SETTING max_bytes_to_merge_at_max_space_in_pool = 1".into())
        .await;
    for (from, rows) in [(0, 6), (100, 4), (200, 5)] {
        insert_into(&db, &["events"], DEC, rows, from).await;
    }
    let delete = |from: u64, to: u64| {
        format!("DELETE FROM events WHERE created_at BETWEEN {DEC} + {from} AND {DEC} + {to}")
    };
    events(delete(0, 1)).await;
    events(delete(100, 199)).await;
    let parts: Vec<(u64, u8)> = ch
        .query(
            "SELECT rows, has_lightweight_delete FROM system.parts WHERE database = currentDatabase() \
             AND table = 'events' AND active ORDER BY min_block_number",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(parts, [(6, 1), (4, 1), (5, 0)]);
    let t0 = start();
    let mut tag = 0;
    let mut run_and_check = async |rows: u64, chain: usize| {
        let at = t0 + 60 * tag;
        let done = run(db.store(), &target, plan(at)).await.unwrap();
        let m = manifest(&target, &done.id).await;
        let e = entry(&m, "events", "202412");
        assert_eq!((e.rows, e.chain.len()), (rows, chain), "{e:?}");
        restores_to_its_rows(&db, &m, &format!("h{tag}_")).await;
        tag += 1;
    };
    run_and_check(9, 0).await;
    events(delete(200, 200)).await;
    run_and_check(8, 1).await;
    events("OPTIMIZE TABLE events PARTITION ID '202412' FINAL".into()).await;
    let left: u64 = ch
        .query(
            "SELECT sum(rows) FROM system.parts WHERE database = currentDatabase() AND table = 'events' AND active",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(left, 8);
    insert_into(&db, &["events"], DEC, 1, 300).await;
    run_and_check(9, 2).await;
    clean(&target).await;
}

// Property: a piece with a part that no read of the parts gave is removed and copied again, so `rows` is never a guess:
// the run ends well with two `BACKUP`s of the partition, and the piece that stays restores to its `rows`. The test gives
// a part another name in the list of files of the first copy, as if the part had come and gone between the two reads.
// Sources of truth: `system.backups`, the rows inserted here and ClickHouse's RESTORE.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_part_is_copied_again() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 7, 0).await;
    let t0 = start();
    let piece = format!("pieces/events/202412/{}", id_of(&db, t0).await);
    let list = format!("{piece}/.backup");
    let other_name = async {
        let text = String::from_utf8(target.get(&list).await.unwrap().unwrap()).unwrap();
        let other = text.replace("/events/202412_", "/events/202412_9");
        assert_ne!(other, text);
        target.put(&list, other.into_bytes()).await.unwrap();
    };
    let hooks = Hooks::awaiting(Point::Copied("events"), other_name);
    let done = run_with(db.store(), &target, plan(t0), hooks)
        .await
        .unwrap();
    let m = manifest(&target, &done.id).await;
    let e = entry(&m, "events", "202412");
    assert_eq!((&e.piece, e.rows), (&piece, 7));
    assert_eq!(restored(&db, &piece, "r_again").await, 7);
    let sql = "SELECT count() FROM system.backups WHERE position(name, ?) > 0 AND status = 'BACKUP_CREATED'";
    let copies = db.clickhouse().query(sql);
    let copies: u64 = copies
        .bind(format!("{}/{piece}", db.name()))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(copies, 2);
    clean(&target).await;
}

// Property (race): while inserts, lightweight deletes and forced merges of one partition go on, each run ends with a
// manifest whose `rows` are those that a restore of its pieces gives, whatever part was replaced between the reads of
// the parts and the `BACKUP`. A run whose copies all met such a part ends with no manifest, the documented end of a
// partition that never rests, and is made again. Source of truth: ClickHouse's RESTORE of each piece. The writer goes on
// until the last run has ended, and the test holds that it wrote in the meantime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_while_the_parts_change() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 50, 0).await;
    let t0 = start();
    let mut rounds = 0;
    let writer = async {
        loop {
            let from = 1_000 + rounds * 10;
            insert_into(&db, &["events"], DEC, 5, from).await;
            let last = DEC + from + 1;
            for sql in [
                format!("DELETE FROM events WHERE created_at BETWEEN {DEC} + {from} AND {last}"),
                "OPTIMIZE TABLE events PARTITION ID '202412' FINAL".to_owned(),
            ] {
                db.clickhouse().query(&sql).execute().await.unwrap();
            }
            rounds += 1;
        }
    };
    let runs = async {
        let mut manifests = Vec::new();
        let mut stopped = 0;
        while manifests.len() < 6 {
            let n = i64::try_from(manifests.len()).unwrap();
            match run(db.store(), &target, plan(t0 + 60 * n)).await {
                Ok(done) => manifests.push(manifest(&target, &done.id).await),
                Err(e) => {
                    assert!(e.to_string().contains("was copied 3 times"), "{e}");
                    stopped += 1;
                    assert!(stopped < 6, "{e}");
                }
            }
        }
        manifests
    };
    let manifests = tokio::select! {
        manifests = runs => manifests,
        () = writer => unreachable!("the writer goes on"),
    };
    assert!(rounds >= 2, "{rounds}");
    let rows = |m: &Manifest| entry(m, "events", "202412").rows;
    assert!(rows(&manifests[5]) > rows(&manifests[0]), "{manifests:?}");
    for (n, m) in manifests.iter().enumerate() {
        let e = entry(m, "events", "202412");
        let held = restored(&db, &e.piece, &format!("r_change{n}")).await;
        assert_eq!(held, e.rows, "{e:?}");
    }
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

/// Why the last `backup run` was refused, as `status backup` reads it; a refusal is no run (docs/spec/deploy.md#backup).
async fn last_refusal(db: &TempDb) -> Option<String> {
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let b = c.backup_status(SystemTime::now()).await.unwrap();
    assert!(b.runs.iter().all(|r| r.by != job::BACKUP_RUN), "{b:?}");
    b.refused.map(|r| r.error)
}

/// Writes the credentials of the test S3 server as the file `path`, under the file rules of
/// docs/spec/security.md#secrets: `write` leaves mode 0666 less the umask, so the mode is set to 0600.
pub(crate) fn credentials_file(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, credentials()).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The bytes of the two copies that `config env` leaves for a backup in the install folder of the test of `db`.
fn copied(db: &TempDb) -> [(&'static str, String); 2] {
    let toml = format!("# the file of {}\n[collect]\n", db.name());
    [
        ("bigbrotr.toml", toml),
        ("env", "BIGBROTR_DATA=./data\n".into()),
    ]
}

/// The `Facts` that the binary gives `backup run` for the target of `db`, with no configuration file, and the folder
/// of the files that they name, written here: the credentials and the two copies. The caller removes it.
fn binary_facts(db: &TempDb) -> (Facts, std::path::PathBuf) {
    let dir =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{}-install", db.name()));
    std::fs::create_dir(&dir).unwrap();
    let credentials = dir.join("backup_credentials");
    credentials_file(&credentials);
    for (name, text) in copied(db) {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let facts = Facts {
        backup_url: Some(target_url(db)),
        credentials,
        copies: dir.clone(),
        ..Facts::default()
    };
    (facts, dir)
}

/// `backup run` of the binary with `facts`.
fn backup_run(facts: &Facts) -> BackupCmd {
    BackupCmd::Run {
        take_over: false,
        tag: None,
        facts: facts.clone(),
    }
}

/// `facts` with a checked configuration: a `disk_free_min` of 1 byte and the ClickHouse share of `"6GB"`.
fn checked(facts: &Facts) -> Facts {
    Facts {
        config: Some(Box::new(Checked {
            disk_free_min: DiskFreeMin::Bytes(1),
            backup_days: KEEP_DAYS,
            clickhouse_share: super::SHARE_6GB,
        })),
        ..facts.clone()
    }
}

// Property (restricted; docs/spec/deploy.md#backup): `backup run` of the binary (`BackupCmd`) needs no key of the
// configuration file, so it runs also when the app did not read the file or the file did not pass its check. `backup
// verify` restores on the disk of the record, so with no `disk_free_min` it never guesses one: it is refused with exit
// 2 and names the key, before the job lock. The reason names both causes, which `Facts` cannot tell apart. Given the
// key, the same command passes. Source of truth: the reason that docs/spec/deploy.md#backup-verify names, the files at
// the target and the `job` rows of PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_verify_needs_disk_free_min() {
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let (facts, install) = binary_facts(&db);
    let verify = BackupCmd::Verify {
        id: None,
        all: false,
        facts: facts.clone(),
    };
    let e = verify.run(db.store(), &mut |_| {}).await.unwrap_err();
    assert_eq!(e.exit_code(), 2, "{e}");
    assert_eq!(
        e.to_string(),
        "backup verify needs disk_free_min of [resources], and the configuration file was not read or did not pass its \
         check; nothing was written"
    );
    assert!(files(&target).await.is_empty());
    assert_eq!(backup_jobs(&db).await, 0);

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
    // The plan and the document say whether a person may stop the run, and what a stop leaves (docs/spec/cli.md#output);
    // those of one day also which partitions it proves (docs/spec/deploy.md#backup-verify, step 2).
    for (all, detail) in [
        (
            true,
            "the proofs of the partitions done stay; run again, it proves the others first",
        ),
        (
            false,
            "it proves the partitions whose turn it is today, then those with no passed proof on a backup of the last 30 \
             days, for up to 1 h; the proofs done stay, and the next run goes on with the others",
        ),
    ] {
        let verify = BackupCmd::Verify {
            id: Some(done.id.clone()),
            all,
            facts: checked(&facts),
        };
        let mut plans = 0;
        let doc = verify.run(db.store(), &mut |_| plans += 1).await.unwrap();
        assert_eq!(plans, 1);
        let doc = serde_json::to_value(&doc).unwrap();
        let stop = serde_json::json!({ "state": "safe", "detail": detail });
        assert_eq!(doc["stop"], stop, "{doc}");
    }
    std::fs::remove_dir_all(&install).unwrap();
    clean(&target).await;
}

// backup::missing_install_files. Property: `backup run` holds the two copies of `config env`, byte for byte, and names
// them in its manifest. With one of the two missing, a FIFO that a writer waits on, of mode 000, or in a folder of mode
// 000, it is refused with exit 2, the path and the fix, before the job lock and before any write at the target. Sources
// of truth: docs/spec/deploy.md#backup, the files made here and those read back from the target, the `job` rows of
// PostgreSQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_install_files() {
    use std::os::unix::fs::PermissionsExt;
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let (facts, install) = binary_facts(&db);
    let copies = install.join("copies");
    std::fs::create_dir(&copies).unwrap();
    let facts = Facts {
        copies: copies.clone(),
        ..checked(&facts)
    };
    let refused = async |name: &str, why: &str| {
        let run = backup_run(&facts).run(db.store(), &mut |_| {}).await;
        let e = run.unwrap_err();
        assert_eq!(e.exit_code(), 2, "{name}: {e}");
        let Error::BackupRefused { reason, fix } = &e else {
            panic!("{name} {why}: {e}");
        };
        let head = format!("{} {why}: ", copies.join(name).display());
        assert!(reason.starts_with(&head), "{reason}");
        assert_eq!(fix, "bigbrotr config env");
    };
    let mode = |path: &std::path::Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let write = || {
        for (name, text) in copied(&db) {
            std::fs::write(copies.join(name), text).unwrap();
        }
    };
    refused("bigbrotr.toml", "is missing").await;
    write();
    mode(&copies, 0o000);
    refused("bigbrotr.toml", "cannot be read: permission denied").await;
    mode(&copies, 0o700);
    for (name, _) in copied(&db) {
        let file = copies.join(name);
        mode(&file, 0o000);
        refused(name, "cannot be read: permission denied").await;
        std::fs::remove_file(&file).unwrap();
        refused(name, "is missing").await;
        let made = std::process::Command::new("mkfifo").arg(&file).status();
        assert!(made.unwrap().success());
        // Its open waits for a reader: the run, if it opened the FIFO, or the read of the test below.
        let writer = std::thread::spawn({
            let file = file.clone();
            move || std::fs::write(file, "later")
        });
        refused(name, "is not a regular file").await;
        assert_eq!(std::fs::read(&file).unwrap(), b"later", "it still waits");
        writer.join().unwrap().unwrap();
        std::fs::remove_file(&file).unwrap();
        write();
    }
    assert!(files(&target).await.is_empty());
    assert_eq!(backup_jobs(&db).await, 0);

    let Report::Run(done) = backup_run(&facts)
        .run(db.store(), &mut |_| {})
        .await
        .unwrap()
    else {
        panic!("not the document of backup run")
    };
    assert!(done.ok);
    let names = ["config/bigbrotr.toml", "config/env"];
    assert_eq!(done.config, names);
    assert_eq!(manifest(&target, &done.id).await.config, names);
    for (name, text) in copied(&db) {
        let path = format!("backups/{}/config/{name}", done.id);
        let held = target.get(&path).await.unwrap();
        assert_eq!(held, Some(text.into_bytes()), "{name}");
    }
    std::fs::remove_dir_all(&install).unwrap();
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
            assert_eq!(last_refusal(db).await, Some(e.to_string()));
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
    let (facts, dir) = binary_facts(&db);
    let facts = checked(&facts);
    let file = facts.credentials.clone();
    std::fs::remove_file(&file).unwrap();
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
        // its rows (#1957). Each record table takes the same path in the run; `presence_changes` keeps its rows of the setup.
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

// Property (docs/spec/config.md#backups): a backup goes when backups of more later days than the key says are there,
// whatever the clock says. A clock that is ten years ahead for two days takes two backups away as two days do, and so
// does the one that is right again; a pause of the host takes one. A run that did not read the configuration removes
// none. Each run says what it kept to, and the plan of a prune until when the newest backup stays at least. Failing
// input: the clock ahead, which left the newest backup alone. Source of truth: the days written here and the listing of
// the target.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kept_by_the_key() {
    const AHEAD: i64 = 3_650;
    let db = TempDb::new().await;
    let target = target(&db).await;
    insert(&db, DEC, 2, 0).await;
    let t0 = start();
    let run_on = async |day: i64, keep_days: Option<u32>| {
        let run_of = Run {
            keep_days,
            ..plan(t0 + day * 86_400)
        };
        let doc = run(db.store(), &target, run_of).await.unwrap();
        assert_eq!(doc.room.kept_days, keep_days);
        (doc.id, ids_at(&target).await)
    };
    let mut ids = Vec::new();
    for day in [0, 1, 2, 3, AHEAD, AHEAD + 1, 4, 60] {
        let (id, there) = run_on(day, Some(3)).await;
        ids.push(id);
        // The newest four days, by the order in which they were made.
        let mut last = ids[ids.len().saturating_sub(4)..].to_vec();
        last.sort_unstable();
        assert_eq!(there, last, "day {day}");
    }
    let (last, there) = run_on(200, None).await;
    assert_eq!(there.len(), 5);

    let action = Action::Before {
        month: Month::parse("2024-01").unwrap(),
        since: History::LiveOnly,
    };
    let (newest, _) = run_on(201, Some(141)).await;
    assert_ne!(newest, last);
    let plan = prune::apply(db.store(), action, None, true).await.unwrap();
    let held = plan.held.unwrap();
    assert_eq!((held.id, held.kept_days), (newest, 141));
    let at = t0 + 201 * 86_400;
    assert_eq!(held.until_ms, (at - at % 60 + 141 * 86_400) * 1_000);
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
    let listed = list::page(&target, usize::MAX, None).await.unwrap();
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
            super::json(&OpsReport::Backup(Report::Run(Box::new(done)))),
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

/// The keys of the settled backup documents that tests/acceptance/restore.sh reads, with the JSON type of each:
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

// Property (#1985): each committed schema of a backup document has each key that the script of the
// restore reads, with the type it reads, and the `format` value it compares; a schema without one of
// them, or with another type or value, fails the check, which names it. Source of truth: the keys of
// tests/acceptance/restore.sh, listed by hand in `READ_KEYS` and `READ_FORMATS`; the committed files.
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
    let (set, install) = binary_facts(&db);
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
    std::fs::remove_dir_all(&install).unwrap();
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

/// The rows of `rank_runs`, of `rank` and of `bb.rank` on `db`, each in hex: the keys in them are no text.
async fn ranking(db: &TempDb) -> [Vec<String>; 3] {
    let target = bigbrotr_store::migrations::Target {
        database: db.name().to_owned(),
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

// Property (docs/spec/deploy.md#backup, "What a backup holds"): a backup holds every run of the ranking, one that did not
// converge too, and neither the keys nor the follows of one, nor what a run that goes on fills: the next run makes them.
// A restore on empty engines gives the same rows of `rank_runs`, no key, and no ranking in `bb.rank`; the row of maintain
// that came back names no run in force and says why there is none, before maintain runs there, and keeps its other fields.
// A backup of an installation with no run verifies and restores too. Source of truth: the rows of A, read before the
// backup, and docs/spec/statistics.md#rank ("The job").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runs_come_back_and_no_key() {
    use bigbrotr_store::ops::backup::verify::{self, Ended, Scope, Verify};
    let a = TempDb::new().await;
    let target = target(&a).await;
    let t0 = start();
    let verified = async |id: &str| {
        let v = Verify {
            disk_free_min: DiskFreeMin::Bytes(1),
            time: Duration::ZERO,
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
        let fields = "SELECT fields::text FROM role_status WHERE role = 'maintain'";
        let fields: String = b.postgres().query_one(fields, &[]).await.unwrap().get(0);
        let fields: Value = serde_json::from_str(&fields).unwrap();
        (ranking(&b).await, fields)
    };
    // What maintain says of a run in force and of a statistic that failed, and what a restore makes of it.
    let said = async |last: u32, converged: bool, after: &str| {
        let row = |state: &str, in_force: Option<u32>, due_ms: Option<i64>| {
            json!({ "keep": "3y", "rank": { "state": state, "in_force": in_force, "due_ms": due_ms, "over": null,
                    "last": { "run": last, "as_of": "2026-12-09", "passes": 80, "converged": converged } } })
        };
        let mut before = row("ready", Some(1), Some(7));
        before["failed"] = json!([{ "table": "kind_day" }]);
        a.postgres()
            .execute(
                "INSERT INTO role_status (role, at, state, since, fields) \
                 VALUES ('maintain', now(), 'running', now(), $1::text::jsonb) \
                 ON CONFLICT (role) DO UPDATE SET fields = EXCLUDED.fields",
                &[&before.to_string()],
            )
            .await
            .unwrap();
        row(after, None, None)
    };
    let named = |m: &Manifest| -> Vec<(String, String)> {
        m.tables
            .iter()
            .filter(|e| e.table.starts_with("rank"))
            .map(|e| (e.table.clone(), e.partition.clone()))
            .collect()
    };

    let word = said(2, false, "no_converged_run").await;
    let none = run(a.store(), &target, plan(t0)).await.unwrap();
    assert!(named(&manifest(&target, &none.id).await).is_empty());
    verified(&none.id).await;
    assert_eq!(
        restored(&none.id).await,
        ([const { Vec::<String>::new() }; 3], word)
    );

    for (n, converged) in [(1, true), (2, false), (3, true)] {
        ranking_run(&a, n, converged).await;
    }
    for q in [
        "INSERT INTO rank_edges VALUES (1, 0, 1), (3, 0, 1)",
        "CREATE TABLE rank_slice AS rank",
        "INSERT INTO rank_slice SELECT * FROM rank",
    ] {
        a.clickhouse().query(q).execute().await.unwrap();
    }
    let [runs, keys, view] = ranking(&a).await;
    assert_eq!([&runs, &keys, &view].map(Vec::len), [3, 4, 2]);
    let word = said(3, true, "computed_anew").await;
    let some = run(a.store(), &target, plan(t0 + 60)).await.unwrap();
    assert_eq!(
        named(&manifest(&target, &some.id).await),
        [("rank_runs".to_owned(), "all".to_owned())]
    );
    verified(&some.id).await;
    assert_eq!(
        restored(&some.id).await,
        ([runs, Vec::new(), Vec::new()], word)
    );
    clean(&target).await;
}
