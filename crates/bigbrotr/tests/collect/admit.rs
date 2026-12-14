//! Admission in the process: real actors, the stage and the chain against replay relays, the hostile ones among
//! them (docs/spec/collect.md#verification, #dedupe-map). The record is read with the SQL of this file.

use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_replay::{Config, Hostile, Rate, Server};
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, RELAYS_AT, count, live_open, urls, wait_until};
use super::{assert_invariants_zero, invariants};

/// The messages that a `Malformed` relay sends first on each `REQ`: one per reject reason of the verification chain
/// (`bad_json`, `duplicate_key`, `missing_field`, `bad_field`, `too_large`, `bad_id`, `bad_sig`), then one valid copy
/// with an unknown key (the doc of `Hostile::Malformed`).
const MALFORMED: u64 = 8;

// Property: every message that a relay sent as an event has one verdict in the session rows (admitted, or one count
// by reason, `too_large` by kind), so the counts sum to the messages sent; an event that one relay gave and three
// more give later, at once, has one body row and one sighting per relay.
// Source of truth: the push list of the replay server and the mode text of `Hostile::Malformed` (8 messages on the
// live `REQ`); `count()` of `events` without FINAL, which shows a repeated body row before a merge.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verdicts_sum_to_copies_read() {
    let db = TempDb::new().await;
    let corpus = synthetic(3);
    let net = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: corpus.clone(),
            relays: 3,
            rate: Rate::off(),
            hostile: vec![Hostile::Malformed],
            classes: Vec::new(),
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let c = Collect::start(&db, &urls(&net));
    live_open(&db, &c, 4).await;

    // Events of now: the `Malformed` relay sent events on the live `REQ` with `limit:0`, so the actor asked it again
    // with `since` now, and an older event would be outside that filter.
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let events = synthetic_at(50, now_s);
    // Relay 0 first, until its copies are in an acknowledged epoch; then the other three at once: their copies are
    // known ids, in a later epoch than the body.
    for e in &events {
        net.publish(0, e.clone());
    }
    wait_until("the first copies are live sightings", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await >= 50
    })
    .await;
    for e in &events {
        for r in 1..4 {
            net.publish(r, e.clone());
        }
    }
    let pushed = u64::try_from(net.pushed().len()).unwrap();
    assert_eq!(pushed, 200);
    wait_until("every pushed copy is a live sighting", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await >= pushed
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let verdicts = count(
        &db,
        "SELECT sum(found) + sum(arraySum(mapValues(rejected))) FROM sessions FINAL WHERE status != 'open'",
    )
    .await;
    assert_eq!(verdicts, pushed + MALFORMED);
    // One oversized message: one count, under the kind of the stored event it was made from.
    let large: Vec<(String, u64)> = db
        .clickhouse()
        .query(
            "SELECT k, sum(v) FROM sessions FINAL ARRAY JOIN mapKeys(rejected) AS k, mapValues(rejected) AS v \
             WHERE startsWith(k, 'too_large') GROUP BY k",
        )
        .fetch_all()
        .await
        .unwrap();
    let kinds: Vec<String> = corpus
        .iter()
        .map(|e| format!("too_large:{}", e.kind.0))
        .collect();
    assert!(
        matches!(&large[..], [(k, 1)] if kinds.contains(k)),
        "{large:?}"
    );
    // 50 pushed ids and the copy with the extra key: each one body row, never one per relay.
    assert_eq!(count(&db, "SELECT count() FROM events").await, 51);
    assert_eq!(
        count(&db, "SELECT count() FROM sightings").await,
        pushed + 1
    );
    assert_invariants_zero(&invariants(&db).await, &log);
}
