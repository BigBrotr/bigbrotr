//! The endpoints of `bigbrotr collect` as a process (docs/spec/deploy.md#monitoring) and the metrics reference of
//! `bigbrotr schema metrics` (docs/spec/code.md#metrics). The relays are replay relays on loopback.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::process::Command;

use bigbrotr_replay::Rate;
use bigbrotr_store::testkit::TempDb;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

mod common;

use common::role::{Collect, replay, urls, wait_until};

/// One GET; `None` when the connection is refused or closed with no answer. A whole answer only: the body has
/// exactly the bytes of its `Content-Length`.
async fn get(addr: SocketAddr, path: &str) -> Option<(u16, String)> {
    let mut s = TcpStream::connect(addr).await.ok()?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: collect\r\n\r\n").as_bytes())
        .await
        .ok()?;
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    if raw.is_empty() {
        return None;
    }
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(body.len(), length, "a cut answer: {text}");
    Some((head[9..12].parse().unwrap(), body.to_owned()))
}

/// The address of the endpoints, from the log line of the role.
async fn listening(c: &Collect) -> SocketAddr {
    wait_until("the endpoints listen", c, || async {
        c.count("metrics endpoints listen") > 0
    })
    .await;
    let log = c.log();
    let line = log
        .lines()
        .find(|l| l.contains("metrics endpoints listen"))
        .unwrap();
    let json: Value = serde_json::from_str(line).unwrap();
    json["addr"].as_str().unwrap().parse().unwrap()
}

// Property: during a collect run against two replay relays, as the SQL users of the role, the endpoints answer from
// the start: `/metrics` lists the `bb_bigbrotr_*` series of the app (the admission names come with #1329), `/healthz`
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
        body.contains("bb_bigbrotr_spot_checks_total{kind=\"need\",result=\"passed\"} 0\n"),
        "{body}"
    );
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
// with every `bb_bigbrotr_*` name of the politeness, spot check, machine and lag rows (admission: #1329), and the
// two permit gauges of core, each as a gauge in bytes.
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
    assert_eq!(lines.next(), Some("| Metric | Type | Unit | Help |"));
    assert_eq!(lines.next(), Some("|---|---|---|---|"));
    let mut names = BTreeSet::new();
    let mut gauges = BTreeSet::new();
    for row in lines {
        let cells: Vec<&str> = row.trim_matches('|').split(" | ").collect();
        assert_eq!(cells.len(), 4, "{row}");
        let name = cells[0].trim().trim_matches('`');
        assert!(name.starts_with("bb_"), "{row}");
        assert!(names.insert(name.to_owned()), "twice: {row}");
        if (cells[1], cells[2]) == ("gauge", "bytes") {
            gauges.insert(name.to_owned());
        }
    }
    for name in ["bb_core_permits_bytes", "bb_core_permits_capacity_bytes"] {
        assert!(gauges.contains(name), "{name}: {text}");
    }
    for name in [
        "bb_bigbrotr_live_lag_seconds",
        "bb_bigbrotr_spot_checks_total",
        "bb_bigbrotr_relays_without_live",
        "bb_bigbrotr_clock_offset_seconds",
    ] {
        assert!(names.contains(name), "{name}: {names:?}");
    }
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
