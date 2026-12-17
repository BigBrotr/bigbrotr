//! The counts of collect on the registry that its `/metrics` serves (docs/spec/code.md#metrics,
//! docs/spec/deploy.md#monitoring): the role counts on the handles of the endpoints, not on handles of its own.

use std::collections::HashMap;
use std::net::SocketAddr;

use bigbrotr_replay::Rate;
use bigbrotr_replay::fixtures::synthetic;
use bigbrotr_store::testkit::TempDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::common::role::{Collect, RELAYS_AT, count, live_open, replay, urls, wait_until};
use super::live_only;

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

const CONNECTIONS: &str = "bb_net_connections_opened_total";
const EVENTS_ROWS: &str = "bb_store_epoch_rows_total{table=\"events\"}";
const SIGHTINGS_ROWS: &str = "bb_store_epoch_rows_total{table=\"sightings\"}";

// Property: the net and store counts of a collect run are on the registry that its `/metrics` serves. Two replay
// relays push the same 100 events live: a scrape before the stop has `bb_net_connections_opened_total` at least 2
// (one socket per relay), and the rows that acknowledged epochs inserted into `events` and `sightings` equal the rows
// of those tables. A scrape at the start lists the counters; scrapes while the relays flood get whole answers
// whose counters never fall; no sample names a relay, an address, an event id or a key.
// Source of truth: the push list of the replay server (100 ids, 200 copies); `count()` of `events` and `sightings`
// without FINAL, which shows a repeated row; one live socket per listed relay (docs/spec/collect.md#live).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn role_counts_in_served_metrics() {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    let addr = listening(&c).await;
    let first = scrape(addr).await.unwrap();
    assert!(first.contains_key(CONNECTIONS), "{first:?}");
    live_open(&db, &c, 2).await;

    let events = synthetic(100);
    for e in &events {
        net.publish(0, e.clone());
        net.publish(1, e.clone());
    }
    assert_eq!(net.pushed().len(), 200);
    // Each scrape while the copies come in: a whole answer, no counter below the scrape before it.
    let last = std::sync::Mutex::new(first);
    wait_until("the scrape counts 200 sightings rows", &c, || async {
        let now = scrape(addr).await.unwrap();
        let mut last = last.lock().unwrap();
        assert_eq!(fallen(&last, &now), Vec::<String>::new());
        *last = now;
        last.get(SIGHTINGS_ROWS).copied() == Some(200.0)
    })
    .await;
    let samples = last.into_inner().unwrap();
    assert!(samples[CONNECTIONS] >= 2.0, "{samples:?}");
    let in_events = count(&db, "SELECT count() FROM events").await;
    assert_eq!(in_events, 100);
    assert_eq!(
        samples.get(EVENTS_ROWS).copied(),
        Some(100.0),
        "{samples:?}"
    );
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
