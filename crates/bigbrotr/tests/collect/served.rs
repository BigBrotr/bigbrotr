//! The counts of collect on the registry that its `/metrics` serves (docs/spec/code.md#metrics,
//! docs/spec/deploy.md#monitoring): the role counts on the handles of the endpoints, not on handles of its own.

use std::collections::HashMap;
use std::net::SocketAddr;

use bigbrotr_replay::Rate;
use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::common::role::recent;
use super::common::role::{Collect, RELAYS_AT, count, live_open, replay, urls, wait_until};
use super::{live_only, live_only_ticking, lock_free};

/// One GET of `/metrics`: the samples by their name with labels, or `None` when the port does not answer. A whole
/// answer only: the body has the bytes of its `Content-Length` and ends with `# EOF`.
pub(super) async fn scrape(addr: SocketAddr) -> Option<HashMap<String, f64>> {
    let mut s = TcpStream::connect(addr).await.ok()?;
    s.write_all(b"GET /metrics HTTP/1.1\r\nHost: collect\r\n\r\n")
        .await
        .ok()?;
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    if raw.is_empty() {
        return None;
    }
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").expect("a head");
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(body.len(), length, "a cut answer: {text}");
    assert!(body.ends_with("# EOF\n"), "{body}");
    Some(
        body.lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let (name, value) = l.rsplit_once(' ').unwrap();
                (name.to_owned(), value.parse().unwrap())
            })
            .collect(),
    )
}

/// The address of the endpoints, from the log line of the role.
pub(super) async fn listening(c: &Collect) -> SocketAddr {
    wait_until("the endpoints listen", c, || async {
        c.count("metrics endpoints listen") > 0
    })
    .await;
    let log = c.log();
    let line = log
        .lines()
        .find(|l| l.contains("metrics endpoints listen"))
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(line).unwrap();
    json["addr"].as_str().unwrap().parse().unwrap()
}

/// The counters of `samples` that a later scrape `then` holds below: a counter never falls in one process.
fn fallen(samples: &HashMap<String, f64>, then: &HashMap<String, f64>) -> Vec<String> {
    samples
        .iter()
        .filter(|(name, _)| {
            name.split('{')
                .next()
                .is_some_and(|n| n.ends_with("_total"))
        })
        .filter(|(name, v)| then.get(*name).is_none_or(|w| w < v))
        .map(|(name, v)| format!("{name}: {v} then {:?}", then.get(name)))
        .collect()
}

const LIVE_LAG: &str = "bb_collect_live_lag_seconds";
const ADMITTED_NEW: &str = "bb_collect_admitted_total{result=\"new\"}";
pub(super) const ADMITTED_KNOWN: &str = "bb_collect_admitted_total{result=\"known\"}";
const CONNECTIONS: &str = "bb_net_connections_opened_total";
const EVENTS_ROWS: &str = "bb_store_epoch_rows_total{table=\"events\"}";
const SIGHTINGS_ROWS: &str = "bb_store_epoch_rows_total{table=\"sightings\"}";

// Property: the counts of a collect run are on the registry that its `/metrics` serves. Two replay relays push the same
// 100 events live: a scrape before the stop has `bb_net_connections_opened_total` at least 2 (one socket per relay),
// 100 `new` and 100 `known` copies admitted, and the rows that acknowledged epochs inserted into `events` and
// `sightings` equal the rows of those tables. A scrape at the start lists the counters, the verdicts at 0; scrapes
// while the relays flood get whole answers whose counters never fall; no sample names a relay, an address, an event id
// or a key.
// Source of truth: the push list of the replay server (100 ids, 200 copies); `count()` of `events` and `sightings`
// without FINAL, which shows a repeated row; one live socket per listed relay (docs/spec/collect.md#live).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn role_counts_in_served_metrics() {
    let db = TempDb::with_views().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    let addr = listening(&c).await;
    let first = scrape(addr).await.unwrap();
    assert!(first.contains_key(CONNECTIONS), "{first:?}");
    for name in [ADMITTED_NEW, ADMITTED_KNOWN, LIVE_LAG] {
        assert_eq!(first.get(name).copied(), Some(0.0), "{name}: {first:?}");
    }
    live_open(&db, &c, 2).await;

    let events = recent(100);
    for e in &events {
        net.publish(0, e.clone());
        net.publish(1, e.clone());
    }
    assert_eq!(net.pushed().len(), 200);
    // Two tasks count an epoch: the writer its rows once the epoch is acknowledged, then the stage the verdicts that the
    // acknowledgement brings. A scrape between the two has the rows and not the verdicts, so the wait is for one scrape
    // with the counts of both.
    let counted = [
        (ADMITTED_NEW, 100.0),
        (ADMITTED_KNOWN, 100.0),
        (EVENTS_ROWS, 100.0),
        (SIGHTINGS_ROWS, 200.0),
    ];
    // Each scrape while the copies come in: a whole answer, no counter below the scrape before it.
    let last = std::sync::Mutex::new(first);
    wait_until(
        "a scrape counts the 200 copies and their 300 rows",
        &c,
        || async {
            let now = scrape(addr).await.unwrap();
            let mut last = last.lock().unwrap();
            assert_eq!(fallen(&last, &now), Vec::<String>::new());
            *last = now;
            let of = |(name, _): &(&str, f64)| last.get(*name).copied().unwrap_or(0.0);
            counted.iter().map(of).sum::<f64>() >= 500.0
        },
    )
    .await;
    let samples = last.into_inner().unwrap();
    assert!(samples[CONNECTIONS] >= 2.0, "{samples:?}");
    for (name, n) in counted {
        assert_eq!(samples.get(name).copied(), Some(n), "{name}: {samples:?}");
    }
    assert_eq!(count(&db, "SELECT count() FROM events").await, 100);
    assert_eq!(count(&db, "SELECT count() FROM sightings").await, 200);

    // No label value is a relay URL, an address, an event id or a key: the per-relay counts are in the session rows.
    let mut words: Vec<String> = vec!["replay.test".into(), RELAYS_AT.to_string()];
    words.extend(urls(&net));
    for e in &events {
        words.push(hex::encode(e.id.0));
        words.push(hex::encode(e.pubkey.0));
    }
    for name in samples.keys() {
        assert!(!words.iter().any(|w| name.contains(w.as_str())), "{name}");
    }

    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}

// Property: the live lag that `/metrics` serves is above 0 while an epoch with a live copy is held, also while a pause
// waits for that epoch, 0 once the role has paused, and the admission counts go on after the resume on the same series.
// A prune takes `prune_pause` while PostgreSQL refuses the `batch` row, so the clean stop of the pause waits for the
// last epoch after the last tick of the run.
// Source of truth: docs/spec/flow.md#metrics (the lag of the stage `record`: the age of the oldest live copy with no
// confirmed epoch, 0 when none waits); docs/spec/collect.md#prune-pause (the pause comes after the last epoch, the
// resume after the lock is free); the two events that the relay pushes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_lag_through_a_held_epoch_and_a_pause() {
    let db = TempDb::with_views().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let c = live_only_ticking(&db, &urls(&net));
    let addr = listening(&c).await;
    let sample = |name: &'static str| async move { scrape(addr).await.unwrap()[name] };
    live_open(&db, &c, 1).await;
    let events = recent(2);

    db.refuse_insert_postgres("batch").await;
    net.publish(0, events[0].clone());
    wait_until("the lag of the held epoch", &c, || async {
        sample(LIVE_LAG).await > 0.0
    })
    .await;
    db.postgres()
        .execute("SELECT pg_advisory_lock(hashtext('prune_pause'))", &[])
        .await
        .unwrap();
    wait_until("collect pauses", &c, || async {
        c.count("collect pauses for a prune") > 0
    })
    .await;
    assert!(sample(LIVE_LAG).await > 0.0, "the last epoch is held");
    assert_eq!(c.count("collect paused for a prune"), 0);
    db.allow_insert_postgres("batch").await;
    wait_until("no lag in the pause", &c, || async {
        c.count("collect paused for a prune") > 0 && sample(LIVE_LAG).await == 0.0
    })
    .await;
    assert_eq!(sample(ADMITTED_NEW).await, 1.0);
    lock_free(&db, &c).await;

    db.postgres()
        .execute("SELECT pg_advisory_unlock(hashtext('prune_pause'))", &[])
        .await
        .unwrap();
    wait_until("collect resumes", &c, || async {
        c.count("collect starts") > 1
    })
    .await;
    live_open(&db, &c, 1).await;
    net.publish(0, events[1].clone());
    wait_until("the copy after the resume counts", &c, || async {
        sample(ADMITTED_NEW).await == 2.0
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
}
