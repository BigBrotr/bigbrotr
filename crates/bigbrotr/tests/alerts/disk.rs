//! A disk that fills, through the binary: maintain reads it on a file system of 64 MB of its own.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use crate::common::role::{Collect, env, wait_until};
use crate::{collect_ticks, receiver, secret, unix_ms};

/// The tick of a collect on the small file system: 60 MB free, and live stops below 12 MB (`disk_free_min` 9 MB). The
/// clock of the host is right, so no rule fires.
async fn ticks(db: &TempDb) {
    // In one commit: a tick of maintain between the two would judge the other disk.
    db.postgres().batch_execute("BEGIN").await.unwrap();
    collect_ticks(db).await;
    let sql = "UPDATE governor SET disk_free = 60000000, stages = jsonb_set(jsonb_set(stages, \
                 '{store,disk_free_min_bytes}', '9000000'), '{store,volume_bytes}', '67108864'); \
               UPDATE role_status SET fields = '{}' WHERE role = 'census'; COMMIT";
    db.postgres().batch_execute(sql).await.unwrap();
}

/// The time of the newest evaluation of the rules, in ms; 0 before the first.
async fn evaluated(db: &TempDb) -> i64 {
    let sql = "SELECT coalesce(max((fields->>'evaluated_ms')::bigint), 0) FROM role_status WHERE role = 'maintain'";
    db.postgres().query_one(sql, &[]).await.unwrap().get(0)
}

// alerts::full_disk_is_one_message. Property: when the disk of the data folder is full, one message goes
// out in the first minute and it names the disk, while PostgreSQL takes no row either. Through the full disk, with a
// collect that gives no tick any more, no other message follows; once there is room and collect goes on, one message
// ends it. `status` gives the disk as the verdict. Hostile: the row of collect says all the time that 60 MB are free,
// the last value that it could write. Restricted: the folder is mounted read-only for maintain in an installation, and
// it is only asked for its free space here. Source of truth: docs/spec/flow.md#one-message; the file system of the
// process, which this test fills through /proc, and the posts that a local server gets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_disk_is_one_message() {
    let namespace = Command::new("unshare").args(["-Urm", "true"]).status();
    if !namespace.is_ok_and(|s| s.success()) {
        assert!(
            std::env::var_os("CI").is_some(),
            "unshare makes no mount namespace"
        );
        eprintln!("hosted CI gives no user namespace: the full disk is not tested here");
        return;
    }
    let db = TempDb::new().await;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("disk")
        .join(db.name());
    let small = dir.join("small");
    std::fs::create_dir_all(&small).unwrap();
    // With no link in it: `/proc/PID/root` follows an absolute one out of the namespace of the process.
    let small = small.canonicalize().unwrap();
    let (port, posts) = receiver(200);
    let mut env = env(&db, &["wss://relay.example.org".to_owned()]);
    let hook = secret(&dir, "notify_url", &format!("http://127.0.0.1:{port}/hook"));
    env.push(("BIGBROTR_NOTIFY_URL_FILE", hook));
    env.push(("BIGBROTR_DISK_DIR", small.display().to_string()));
    ticks(&db).await;
    let mut run = Command::new("unshare");
    run.args(["-Urm", "sh", "-c"])
        .arg("mount -t tmpfs -o size=64m tmpfs \"$BIGBROTR_DISK_DIR\" && exec \"$0\" maintain")
        .arg(env!("CARGO_BIN_EXE_bigbrotr"));
    let maintain = Collect::run(run, &env, Stdio::null());
    let sent = || -> Vec<Value> {
        let posts = posts.lock().unwrap();
        let body = |post: &String| serde_json::from_str(post.split_once('\n').unwrap().1).unwrap();
        posts.iter().map(body).collect()
    };
    wait_until("the rules are evaluated", &maintain, || async {
        ticks(&db).await;
        evaluated(&db).await > 0
    })
    .await;
    assert!(sent().is_empty(), "{:?}", sent());

    // From here on nothing writes a row: collect and PostgreSQL are on the same disk.
    db.refuse_insert_postgres("alert_state").await;
    let fill = PathBuf::from(format!("/proc/{}/root", maintain.pid()))
        .join(small.strip_prefix("/").unwrap())
        .join("fill");
    let zeros = vec![0_u8; 80 << 20];
    let full = std::fs::write(&fill, &zeros).unwrap_err();
    assert_eq!(full.kind(), std::io::ErrorKind::StorageFull, "{full}");
    let since = Instant::now();
    wait_until("the first message", &maintain, || async {
        !sent().is_empty()
    })
    .await;
    assert!(since.elapsed() < Duration::from_secs(60), "{since:?}");
    let first = sent().remove(0);
    assert_eq!(first["alert"], "CollectionPaused", "{first}");
    assert_eq!(first["type"], "firing");
    assert_eq!(first["severity"], "critical");
    assert_eq!(first["verdict"], "fail");
    assert!(
        first["text"].as_str().unwrap().contains("0 MB free"),
        "{first}"
    );

    // Two minutes of evaluations at 10 s would take the test too long: 40 s make the row of collect older than 30 s.
    db.allow_insert_postgres("alert_state").await;
    let until = unix_ms() + 40_000;
    wait_until("collect is silent", &maintain, || async {
        evaluated(&db).await > until
    })
    .await;
    assert_eq!(sent().len(), 1, "{:#?}", sent());

    std::fs::remove_file(&fill).unwrap();
    wait_until("the end of the alert", &maintain, || async {
        ticks(&db).await;
        sent().len() > 1
    })
    .await;
    let from = unix_ms();
    wait_until("one evaluation more", &maintain, || async {
        ticks(&db).await;
        evaluated(&db).await > from
    })
    .await;
    let sent: Vec<(String, String)> = sent()
        .iter()
        .map(|p| {
            let of = |key: &str| p[key].as_str().unwrap().to_owned();
            (of("alert"), of("type"))
        })
        .collect();
    let of_disk = |kind: &str| ("CollectionPaused".to_owned(), kind.to_owned());
    assert_eq!(
        sent,
        [of_disk("firing"), of_disk("resolved")],
        "{}",
        maintain.log()
    );
    maintain.kill();
    std::fs::remove_dir_all(&dir).unwrap();
}
