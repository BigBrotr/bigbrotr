//! The two alert targets through the binary on the engines of compose.yaml (docs/spec/flow.md#alerts,
//! docs/spec/security.md#secrets): `bigbrotr maintain` reaches both, every surface says that they are on, and none
//! holds a byte of their URLs.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_store::ops::backup::target::Target;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::role_status::{self, Role, RoleStatus, State};
use bigbrotr_store::testkit::TempDb;
use serde_json::json;

#[path = "alerts/clock.rs"]
mod clock;
mod common;
#[path = "alerts/disk.rs"]
mod disk;
#[path = "alerts/doctor.rs"]
mod doctor;
#[path = "../../census/tests/common/clock.rs"]
mod hosts_clock;
#[path = "alerts/notify.rs"]
mod notify;

use common::role::{Collect, clickhouse_admin_url, env, wait_until};

/// A local HTTP/1 server that answers each request with `code`; its port and what it read: the request line of each
/// request, then its body.
fn receiver(code: u16) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&got);
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let (mut first, mut length) = (String::new(), 0);
            reader.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            first.push_str(&String::from_utf8(body).unwrap());
            sink.lock().unwrap().push(first);
            let answer =
                format!("HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            socket.write_all(answer.as_bytes()).unwrap();
        }
    });
    (port, got)
}

/// A secret file of mode 0600 with `url` on its line.
fn secret(dir: &Path, name: &str, url: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, format!("{url}\n")).unwrap();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
    path.display().to_string()
}

fn unix_ms() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    i64::try_from(now.as_millis()).unwrap()
}

/// The `governor` row of a collect that ticks now.
async fn governor_ticks(db: &TempDb) {
    let (now, ms) = (SystemTime::now(), unix_ms());
    let collect = json!({
        "at_ms": ms, "since_ms": 1_700_000_000_000_i64,
        "relays": { "live": 1, "beyond_live_budget": 0, "beyond_traffic": 0, "no_live": { "auth_required": 0, "blocked": 0, "broad_filters_refused": 0 }, "connecting": 0, "first_dial": 0, "first_dial_s": null, "spent": 0, "backoff": 0, "paused": 0, "refusing": 0,
                    "history": 1, "history_done": 0, "history_begun": 0 },
        "ingest": { "events_per_s": 6.4, "received_per_s": 43.1, "dedupe_hit_share": 0.997,
                    "repeated_bodies_share": 0.0125 },
        "lag": { "admit_s": 0.03, "derived_s": 0.9, "live_p95_s": 1.8 },
        "memory": { "used_bytes": 402_653_184u64, "limit_bytes": 1_638_924_288u64 },
        "history": { "since": "all", "months": 85, "months_done": 7 },
        "sizes": { "live_connections": 1, "history_connections": 1, "live_pool_bytes": 16000000,
                   "cold_quota_bytes": 16000000, "cold_per_relay_bytes": 2097152 },
        "stages": {
            "sockets": { "live": 1, "live_bytes_per_s": 1.0e5, "read_pause_s": 0.0, "out_of_live": 0,
                         "history": 1, "history_requests": 1, "history_bytes_per_s": 1.0e6, "history_bytes_60s": 60_000_000u64 },
            "hosts": { "paused": 0, "refusing_24h": 0, "hosts": 1, "holding": 0 },
            "permits": { "live_bytes": 1_000_000u64, "history_bytes": 10_000_000u64 },
            "admission": { "queue_bytes": 1000u64, "oldest_ms": 3, "received_per_s": 43.1, "new_share": 0.15,
                           "verify_busy_share": null },
            "dedupe": { "waiting": 0, "oldest_ms": 0 },
            "writer": { "oldest_ms": 900, "cold_bytes": 0u64, "cold_holds": false },
            "wanted": { "oldest_ms": 0u64, "fetch_per_s": 0.0 },
            "derived": { "tables": [], "oldest_ms": 0 }
        }
    });
    let g = Governor {
        at: now,
        credit: 1 << 29,
        cap: 1 << 30,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(7.0),
        m: Some(0.03),
        l: Some(0.04),
        delayed: 0,
        rejected: 0,
        disk_free: 212_118_002_176,
        wanted: 0,
        reason: "calm: credit up".to_owned(),
        stages: json!({ "transfer": {}, "collect": collect,
                        "store": { "tables_bytes": 312_004_118u64, "volume_bytes": 500_000_000_000u64,
                                   "disk_free_min_bytes": 10_000_000_000u64 } }),
    };
    row::upsert(db.postgres(), &g).await.unwrap();
}

/// `governor_ticks`, beside a census whose host clock is off by 2 min: `ClockOffset` fires at once, and its severity
/// `warn` keeps the heartbeat; and beside a serve that its operator stopped, so it is not down.
async fn collect_ticks(db: &TempDb) {
    governor_ticks(db).await;
    let off = [("clock_offset_s".to_owned(), json!(120))];
    for (role, state, fields) in [
        (
            Role::Census,
            State::Running,
            serde_json::Map::from_iter(off),
        ),
        (Role::Serve, State::Stopped, serde_json::Map::new()),
    ] {
        let row = RoleStatus {
            role,
            at: SystemTime::now(),
            state,
            since: SystemTime::now(),
            fields,
        };
        role_status::upsert(db.postgres(), &row).await.unwrap();
    }
}

/// `docker compose` on the compose.yaml of this checkout.
fn compose(args: &[&str]) -> std::process::Output {
    Command::new("docker")
        .args(["compose", "-f"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../compose.yaml"))
        .args(args)
        .output()
        .unwrap()
}

/// `bigbrotr backup run` in the install folder `dir` to the service s3 of compose.yaml, in a folder of the test bucket
/// named as the database: the output, then each file of the backup, its PostgreSQL copies unpacked. The key and the
/// bucket are those of `crates/store/tests/ops/backup.rs`: ClickHouse keeps them in one named collection of the server,
/// so every test writes the same.
async fn backup(db: &TempDb, dir: &Path, env: &[(&str, String)]) -> Vec<(String, String)> {
    const KEYS: &str = "bigbrotr-test bigbrotr-test-secret";
    let up = compose(&["up", "-d", "--wait", "--no-recreate", "s3"]);
    assert!(up.status.success(), "{up:?}");
    // Exit 1 when an earlier test made it.
    let bucket = "echo 's3.bucket.create -name bigbrotr-test' | weed shell";
    compose(&["exec", "-T", "s3", "sh", "-c", bucket]);
    let url = format!(
        "s3://bigbrotr-test/{}?endpoint=http://127.0.0.1:18333",
        db.name()
    );
    let target = Target::parse(&url, || Ok(KEYS.to_owned())).unwrap();
    // The server answers its health URL before it takes a write; a PUT waits for that.
    let mut ready = false;
    for _ in 0..4 {
        ready = ready || target.put("backups/ready", b"ready".to_vec()).await.is_ok();
    }
    assert!(ready, "the test S3 takes no object write");
    target.delete("backups/ready").await.unwrap();

    common::copies(dir);
    std::fs::copy(dir.join(".env"), dir.join("deploy/config/env")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["backup", "run"])
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .env("BIGBROTR_BACKUP_URL", url)
        .env(
            "BIGBROTR_BACKUP_CREDENTIALS_FILE",
            secret(dir, "backup_credentials", KEYS),
        )
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    let text = String::from_utf8_lossy(&text).into_owned();
    assert!(out.status.success(), "{text}");
    let mut found = vec![("backup run".to_owned(), text)];
    let mut folders = vec!["backups".to_owned(), "pieces".to_owned()];
    while let Some(folder) = folders.pop() {
        for name in target.children(&folder).await.unwrap() {
            let path = format!("{folder}/{name}");
            match target.get(&path).await.unwrap() {
                None => folders.push(path),
                Some(bytes) => {
                    let bytes = match path.ends_with(".zst") {
                        true => zstd::decode_all(bytes.as_slice()).unwrap(),
                        false => bytes,
                    };
                    found.push((path, String::from_utf8_lossy(&bytes).into_owned()));
                }
            }
        }
    }
    target.remove("backups").await.unwrap();
    target.remove("pieces").await.unwrap();
    found
}

// alert_urls_never_printed, alerts::targets_never_printed. Property: with a URL in each secret file that holds a name,
// a password, a path and a query, `bigbrotr maintain` posts to the first (which answers 503) and sends the heartbeat to
// the second. `config check` and `status` say that both are on, `status` since when the posts fail. No byte of either
// URL is in the output of `config check`, `status` and `doctor`, as text or as JSON, in the log of maintain at its most
// verbose level through a failed post and a clean stop, or in a file of a backup of the install folder that holds the
// two secret files, taken after the posts.
// Source of truth: docs/spec/security.md#secrets and #outbound (the test of that name), the markers written here, the
// requests that the receivers read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn alert_urls_never_printed() {
    let db = TempDb::with_views().await;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("alerts")
        .join(db.name());
    std::fs::create_dir_all(&dir).unwrap();
    let (hook, posts) = receiver(503);
    let (dead_man, beats) = receiver(200);
    let url = |port: u16, m: &str| {
        format!("http://user-{m}:word-{m}@127.0.0.1:{port}/path-{m}?token=query-{m}")
    };
    let secrets = dir.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    let mut env = env(&db, &["wss://relay.example.org".to_owned()]);
    env.retain(|(k, _)| *k != "BIGBROTR_CLICKHOUSE_URL" && *k != "BB_TEST_HOSTS");
    env.extend([
        ("BIGBROTR_CLICKHOUSE_URL", clickhouse_admin_url(&db)),
        (
            "BIGBROTR_NOTIFY_URL_FILE",
            secret(&secrets, "notify_url", &url(hook, "5d2b81e0")),
        ),
        (
            "BIGBROTR_HEARTBEAT_URL_FILE",
            secret(&secrets, "heartbeat_url", &url(dead_man, "7f3a9c1e")),
        ),
    ]);
    let lines: String = env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    std::fs::write(dir.join(".env"), lines).unwrap();
    collect_ticks(&db).await;
    let maintain = Collect::role("maintain", &env, &["-vv"], Stdio::null());
    wait_until("the failed post and the heartbeat are stored", &maintain, || async {
        collect_ticks(&db).await;
        let sql = "SELECT (SELECT count(*) FROM alert_state WHERE notify_error = 'HTTP 503') \
                     * (SELECT count(*) FROM alert_state WHERE alert = 'heartbeat' AND notified_at IS NOT NULL)";
        let n: i64 = db.postgres().query_one(sql, &[]).await.unwrap().get(0);
        n > 0 && !beats.lock().unwrap().is_empty()
    })
    .await;
    assert_eq!(
        posts.lock().unwrap()[0].lines().next(),
        Some("POST /path-5d2b81e0?token=query-5d2b81e0 HTTP/1.1")
    );
    assert_eq!(
        beats.lock().unwrap()[0].trim(),
        "GET /path-7f3a9c1e?token=query-7f3a9c1e HTTP/1.1"
    );

    let mut texts = Vec::new();
    for args in [
        &["config", "check"][..],
        &["config", "check", "--json"],
        &["status"],
        &["status", "--json"],
        &["status", "-q"],
        &["doctor"],
        &["doctor", "--json"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(args)
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.stdout.is_empty(), "{args:?}: {text}");
        texts.push((args.join(" "), text));
    }
    let of = |command: &str| &texts.iter().find(|(c, _)| c == command).unwrap().1;
    let check = of("config check");
    assert!(
        check.contains("\nalerts\tnotify on · heartbeat on\n"),
        "{check}"
    );
    let status = of("status");
    let line = status.lines().find(|l| l.starts_with("notify\t")).unwrap();
    assert!(
        line.starts_with("notify\ton\theartbeat on\terror: last alert failed since ")
            && line.ends_with(" UTC: HTTP 503"),
        "{line}"
    );

    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
    assert!(
        log.contains("\"alert_target\":\"notify\"") && log.contains("HTTP 503"),
        "the failed post is in the log: {log}"
    );
    texts.push(("the log of maintain".to_owned(), log));
    let files = backup(&db, &dir, &env).await;
    for (file, part) in [
        ("/postgres/alert_state.copy.zst", "ClockOffset"),
        ("/postgres/role_status.copy.zst", "maintain"),
        ("/config/env", "BIGBROTR_NOTIFY_URL_FILE="),
    ] {
        assert!(
            files
                .iter()
                .any(|(f, text)| f.ends_with(file) && text.contains(part)),
            "no {file} with {part}"
        );
    }
    texts.extend(files);
    let markers = [
        "5d2b81e0".to_owned(),
        "7f3a9c1e".to_owned(),
        format!("127.0.0.1:{hook}"),
        format!("127.0.0.1:{dead_man}"),
    ];
    for (what, text) in &texts {
        for marker in &markers {
            assert!(
                !text.contains(marker.as_str()),
                "{marker} in {what}: {text}"
            );
        }
    }
}
