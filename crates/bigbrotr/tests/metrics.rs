//! The endpoints of `bigbrotr collect` as a process (docs/spec/deploy.md#monitoring) and the metrics reference of
//! `bigbrotr schema metrics` (docs/spec/code.md#metrics). The relays are replay relays on loopback.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::process::Command;

use bigbrotr_replay::Rate;
use bigbrotr_store::testkit::TempDb;
use tokio::net::TcpStream;

mod common;

use common::role::{Collect, get, listening, replay, urls, wait_until};

// Property: during a collect run against two replay relays, as the SQL users of the role, the endpoints answer from
// the start: `/metrics` lists the `bb_collect_*` series and the build, and no verdict, which maintain gives; `/healthz`
// answers 200, `/readyz` 503 while no epoch can commit, 200 once an epoch is acknowledged, then 503 with the age when
// the `batch` row is set 31 s old and no newer one can commit, and 200 again when it can. The port is bound on
// 127.0.0.1 only, and a scrape or a probe during the clean stop gets a whole answer or none.
// Source of truth: docs/spec/deploy.md#monitoring (the endpoint table); docs/spec/collect.md#start-stop-crash ("Ready":
// an epoch acknowledged in the last 30 s); the `batch` rows set by this SQL with the clock of PostgreSQL, the clock of
// this host; Linux refuses a connect to an address where nothing listens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn endpoints() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    // No epoch can commit until the start is checked: the start is not ready.
    db.refuse_insert_postgres("batch").await;
    let c = Collect::start(&db, &urls(&net));
    let addr = listening(&c).await;
    assert!(addr.ip().is_loopback());

    // At the start, before the engines answer or an epoch is acknowledged: whole answers.
    let (status, body) = get(addr, "/metrics").await.unwrap();
    assert_eq!(status, 200);
    assert!(
        body.contains("bb_collect_spot_checks_total{kind=\"need\",result=\"passed\"} 0\n"),
        "{body}"
    );
    let commit = option_env!("BIGBROTR_BUILD_COMMIT").map_or("", |c| &c[..7]);
    let version = env!("CARGO_PKG_VERSION");
    assert!(
        body.contains(&format!(
            "bb_build_info{{version=\"{version}\",commit=\"{commit}\"}} 1\n"
        )),
        "{body}"
    );
    assert!(!body.contains("bb_verdict{"), "{body}");
    assert_eq!(get(addr, "/healthz").await, Some((200, "alive\n".into())));
    assert_eq!(
        get(addr, "/readyz").await,
        Some((
            503,
            "collect is not ready: no epoch of collect is acknowledged yet\n".into()
        ))
    );
    db.allow_insert_postgres("batch").await;
    wait_until("/readyz answers 200", &c, || async {
        get(addr, "/readyz").await.unwrap().0 == 200
    })
    .await;

    // Bound on 127.0.0.1 alone: another loopback address has nothing on the port.
    let other = SocketAddr::from(([127, 0, 0, 3], addr.port()));
    assert!(TcpStream::connect(other).await.is_err());

    // No epoch commits from now on, so no newer `batch` row comes after the update.
    db.refuse_insert_postgres("batch").await;
    db.postgres()
        .execute(
            "UPDATE batch SET w = now() - interval '31 s' WHERE writer = 'collect'",
            &[],
        )
        .await
        .unwrap();
    let (status, body) = get(addr, "/readyz").await.unwrap();
    assert_eq!(status, 503, "{body}");
    assert!(body.starts_with("collect is not ready: W is 3"), "{body}");
    db.allow_insert_postgres("batch").await;
    wait_until("/readyz answers 200 again", &c, || async {
        get(addr, "/readyz").await.unwrap().0 == 200
    })
    .await;

    // Scrapes and probes until the port closes, during the clean stop: each a whole answer. A probe may find the
    // engines gone or W old, so it is 200 or 503 with a reason.
    let scrapes = tokio::spawn(async move {
        let mut answered = 0;
        while let Some((status, body)) = get(addr, "/metrics").await {
            assert_eq!(status, 200);
            assert!(body.ends_with("# EOF\n"));
            answered += 1;
            let Some((status, body)) = get(addr, "/readyz").await else {
                break;
            };
            assert!(
                (status, body.as_str()) == (200, "ready\n")
                    || (status == 503 && body.starts_with("collect is not ")),
                "{status} {body}"
            );
        }
        answered
    });
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(scrapes.await.unwrap() > 0);
    assert!(TcpStream::connect(addr).await.is_err());
}

// Property: `bigbrotr schema metrics` exits 0 and prints a Markdown table with one row per metric, each name once,
// with every `bb_collect_*` name of the lag, politeness, admission and spot check rows, and the two permit gauges of
// core, each as a gauge in bytes. The offset of the clock has a row and no source yet, so no name: a gauge that nothing
// sets would read 0, a clock in time (#2168).
// Source of truth: docs/spec/flow.md#metrics, the names, types and units copied here by hand.
#[test]
fn schema_metrics() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["schema", "metrics"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("| Metric | Type | Unit | Labels | Help |")
    );
    assert_eq!(lines.next(), Some("|---|---|---|---|---|"));
    let mut names = BTreeSet::new();
    let mut gauges = BTreeSet::new();
    for row in lines {
        let cells: Vec<&str> = row.trim_matches('|').split(" | ").collect();
        assert_eq!(cells.len(), 5, "{row}");
        let name = cells[0].trim().trim_matches('`');
        assert!(name.starts_with("bb_"), "{row}");
        assert!(names.insert(name.to_owned()), "twice: {row}");
        if (cells[1], cells[2]) == ("gauge", "bytes") {
            gauges.insert(name.to_owned());
        }
    }
    for name in ["bb_permits_bytes", "bb_permits_capacity_bytes"] {
        assert!(gauges.contains(name), "{name}: {text}");
    }
    let app: Vec<&str> = names
        .iter()
        .filter_map(|n| n.strip_prefix("bb_collect_"))
        .collect();
    assert_eq!(
        app,
        [
            "admitted_total",
            "dedupe_hit_ratio",
            "fallback_queue",
            "live_lag_seconds",
            "relays_without_live",
            "spot_checks_total",
            "unserved_ids_total",
        ]
    );
}

// Property: the endpoints of the role need its own environment only; an address that is not one exits 2 before the
// role starts, and a port that another socket holds exits 1.
// Source of truth: docs/spec/cli.md#exit-codes (2: wrong usage; 1: failure); a port held by this test.
#[test]
fn listen_address_refused() {
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("collect")
        .env("BIGBROTR_METRICS_LISTEN", "collect:9464")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .arg("collect")
        .env(
            "BIGBROTR_METRICS_LISTEN",
            held.local_addr().unwrap().to_string(),
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot be bound"),
        "{out:?}"
    );
}
