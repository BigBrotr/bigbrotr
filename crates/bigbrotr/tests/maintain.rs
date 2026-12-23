//! `bigbrotr maintain` as a process on the engines of compose.yaml: its endpoints and `bigbrotr health maintain`
//! (docs/spec/deploy.md#monitoring).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::{Command, Output, Stdio};

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

mod common;

use common::proxy::Proxy;
use common::role::{Collect, clickhouse_admin_url, env, get, listening, wait_until};

/// `bigbrotr <args>` with the environment `env`, to its end.
fn bigbrotr(args: &[&str], env: &[(&str, String)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The exit code of `bigbrotr health maintain` and its line on stderr, with nothing on stdout.
fn health(env: &[(&str, String)]) -> (Option<i32>, String) {
    let out = bigbrotr(&["health", "maintain"], env);
    assert!(out.stdout.is_empty(), "{out:?}");
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

/// A field of the status row of maintain, as text.
async fn field(db: &TempDb, sql: &str) -> Option<String> {
    let sql = format!("SELECT ({sql})::text FROM role_status WHERE role = 'maintain'");
    let row = db.postgres().query_opt(&sql, &[]).await.unwrap();
    row.and_then(|r| r.get(0))
}

// maintain::endpoints. Property: while the first tick waits (another session holds `alert_state`, which it reads),
// `/healthz` answers 200, `/readyz` answers 503 with the reason and `bigbrotr health maintain` exits 1 with the same
// line, also right after a run whose last tick is seconds old. After the first tick both are ready, and a scrape has a
// series per alert rule. While ClickHouse does not answer both say so at once, and no tick counts; with it back both are
// ready again. A second maintain on the port exits 1 with the address and writes no status row. After a clean stop
// `health maintain` exits 1. No answer holds a password. Source of truth: docs/spec/deploy.md#monitoring,
// docs/spec/cli.md#short-commands (`health`), the lock and the proxy of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn endpoints() {
    let db = TempDb::new().await;
    let url = clickhouse_admin_url(&db);
    let (login, rest) = url.split_once('@').unwrap();
    let (host, name) = rest.split_once('/').unwrap();
    let proxy = Proxy::to(host.to_owned()).await;
    let mut env = env(&db, &["wss://relay.example.org".to_owned()]);
    env.retain(|(k, _)| *k != "BIGBROTR_CLICKHOUSE_URL" && *k != "BB_TEST_HOSTS");
    env.push((
        "BIGBROTR_CLICKHOUSE_URL",
        format!("{login}@{}/{name}", proxy.addr),
    ));
    let no_tick = "maintain is not ready: no tick that both engines answered has ended yet\n";
    assert_eq!(health(&env), (Some(1), no_tick.to_owned()));

    db.postgres()
        .batch_execute(
            "INSERT INTO role_status (role, at, state, since, fields) VALUES ('maintain', now(), 'running', now(), \
               jsonb_build_object('answered_ms', (extract(epoch FROM now()) * 1000)::bigint)); \
             BEGIN; LOCK TABLE alert_state",
        )
        .await
        .unwrap();
    let maintain = Collect::role("maintain", &env, &[], Stdio::null());
    let at = listening(&maintain).await;
    wait_until("/readyz knows the run", &maintain, || async {
        get(at, "/readyz").await == Some((503, no_tick.to_owned()))
    })
    .await;
    assert_eq!(get(at, "/healthz").await.unwrap().0, 200);
    assert_eq!(health(&env), (Some(1), no_tick.to_owned()));

    db.postgres().batch_execute("COMMIT").await.unwrap();
    let ready = Some((200, "ready\n".to_owned()));
    wait_until("the first tick", &maintain, || async {
        get(at, "/readyz").await == ready
    })
    .await;
    assert_eq!(health(&env), (Some(0), String::new()));
    let (status, scrape) = get(at, "/metrics").await.unwrap();
    assert_eq!(status, 200);
    for series in [
        "bb_jobs_alerts_firing{alert=\"BackupLate\"} 0",
        "bb_jobs_notify_failed_total 0",
        "bb_jobs_heartbeat_sent_total 0",
    ] {
        assert!(scrape.lines().any(|l| l == series), "{series}: {scrape}");
    }

    let since = field(&db, "since").await;
    let mut taken = env.clone();
    taken.push(("BIGBROTR_METRICS_LISTEN", at.to_string()));
    let out = bigbrotr(&["maintain"], &taken);
    let said = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains(&at.to_string()), "{said}");
    assert_eq!(field(&db, "since").await, since);

    proxy.set(false);
    let (status, reason) = get(at, "/readyz").await.unwrap();
    assert_eq!(status, 503, "{reason}");
    let (code, line) = health(&env);
    assert_eq!(code, Some(1), "{line}");
    // The end of each line is the error of the connection that was cut, which the client words by its moment.
    for said in [&reason, &line] {
        let why = "maintain is not ready: ClickHouse does not answer: ";
        assert!(said.starts_with(why), "{said}");
    }
    assert!(
        !reason.contains(login.rsplit_once(':').unwrap().1),
        "{reason}"
    );
    assert_eq!(get(at, "/healthz").await.unwrap().0, 200);
    let down = "ClickHouse did not answer at the end of the tick";
    wait_until("the first tick without ClickHouse", &maintain, || async {
        maintain.count(down) == 1
    })
    .await;
    let answered = field(&db, "fields->'answered_ms'").await;
    wait_until("the second one", &maintain, || async {
        maintain.count(down) == 2
    })
    .await;
    assert_eq!(field(&db, "fields->'answered_ms'").await, answered);

    proxy.set(true);
    wait_until("ready again", &maintain, || async {
        get(at, "/readyz").await == ready
    })
    .await;
    assert_eq!(health(&env).0, Some(0));

    let (ended, log) = maintain.term().await;
    assert_eq!(ended.code(), Some(0), "{log}");
    let row: Value =
        serde_json::from_str(&field(&db, "to_jsonb(role_status)").await.unwrap()).unwrap();
    assert_eq!(row["state"], "stopped");
    let stopped = "maintain is not ready: it is stopped\n".to_owned();
    assert_eq!(health(&env), (Some(1), stopped));
}
