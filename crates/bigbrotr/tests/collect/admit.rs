//! Admission in the process: real actors, the stage and the chain against replay relays, the hostile ones among
//! them (docs/spec/collect.md#verification, #dedupe-map, #levels). The record is read with the SQL of this file.

use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::{Event, EventId, Kind};
use bigbrotr_replay::fixtures::{synthetic, synthetic_at};
use bigbrotr_replay::loadtest::row5;
use bigbrotr_replay::{Config, Hostile, Rate, Server};
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, RELAYS_AT, count, live_open, replay, urls, wait_until};
use super::{assert_invariants_zero, env, invariants, live_only};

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
    let c = live_only(&db, &urls(&net));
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

// Property: collect admits with the kind policy of v0.2: an ephemeral kind is `skip`, so its copy is counted
// `skipped` before any check, also with a false signature (never `bad_sig`), and leaves no row; the other kinds are
// stored at `full`.
// Source of truth: docs/spec/collect.md#verification (`skipped` counted before any check), docs/spec/config.md#kinds
// (an ephemeral kind that no rule names is `skip`; the file of this test has no rule), and the events published here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ephemeral_kinds_skipped() {
    let db = TempDb::new().await;
    let net = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: Vec::new(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 1).await;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let events = synthetic_at(3, now_s);
    // The id of the new content under kind 20001, and the signature of the old id: false.
    let mut ephemeral = events[0].clone();
    ephemeral.kind = Kind(20_001);
    ephemeral.id = ephemeral.computed_id();
    // One socket keeps its order: once the two later copies are sightings, the first was counted.
    for e in [&ephemeral, &events[1], &events[2]] {
        net.publish(0, e.clone());
    }
    wait_until("the stored kinds are sightings", &c, || async {
        count(&db, "SELECT count() FROM sightings").await >= 2
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");

    let rejected = |key: &'static str| {
        let db = &db;
        async move {
            count(
                db,
                &format!(
                    "SELECT sum(rejected['{key}']) FROM sessions FINAL WHERE status != 'open'"
                ),
            )
            .await
        }
    };
    assert_eq!(rejected("skipped").await, 1);
    assert_eq!(rejected("bad_sig").await, 0);
    assert_eq!(
        count(&db, "SELECT count() FROM events WHERE level = 'full'").await,
        2
    );
    assert_eq!(count(&db, "SELECT count() FROM events").await, 2);
    assert_eq!(count(&db, "SELECT count() FROM sightings").await, 2);
}

/// collect on the relays `urls` with `[collect.kinds]` holding `kinds`, written beside the file of `live_only`.
fn with_kinds(db: &TempDb, urls: &[String], name: &str, kinds: &str) -> Collect {
    let mut env = env(db, urls);
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            let file = std::fs::read_to_string(&*value).unwrap();
            let path = value.replace(".toml", &format!("-{name}.toml"));
            std::fs::write(&path, format!("{file}\n[collect.kinds]\n{kinds}")).unwrap();
            *value = path;
        }
    }
    Collect::spawn(&env, &[], Stdio::null())
}

/// `(kind, level, content, signature as hex)` of each body row of `ids`, by kind and id.
async fn bodies(db: &TempDb, ids: &[EventId]) -> Vec<(u16, String, String, String)> {
    let list: Vec<String> = ids
        .iter()
        .map(|id| format!("unhex('{}')", hex::encode(id.0)))
        .collect();
    db.clickhouse()
        .query(&format!(
            "SELECT kind, toString(level), content, lower(hex(sig)) FROM events FINAL WHERE id IN ({}) ORDER BY kind, id",
            list.join(", ")
        ))
        .fetch_all::<(u16, String, String, String)>()
        .await
        .unwrap()
}

/// What admission keeps of `e` at `level` (docs/spec/collect.md#levels): all of it at `full`; all but the content at
/// `lean`, so tags and signature stay.
fn kept(e: &Event, level: &str) -> (u16, String, String, String) {
    let content = if level == "full" { e.content.clone() } else { String::new() };
    (e.kind.0, level.to_owned(), content, hex::encode(e.sig))
}

// Property: admission stores each copy at the level of its kind in `[collect.kinds]`: kinds 4 and 1059 of the
// `encrypted` group at `encrypted = "lean"` keep their signature and tags and lose their content; a kind rule
// `"4" = "full"` beats the group, so kind 4 keeps its content after a restart while kind 1059 stays `lean`; the kinds
// outside the group take the default. Restricted: the events are `p`-tagged to a key that is no session's, as the
// restricted events of the load test; collect stores them all the same (the group decides storage only). Sources of
// truth: docs/spec/config.md#kinds (precedence) and #encrypted, docs/spec/collect.md#levels (what `lean` keeps); the
// signed events published here; the body rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn encrypted_group() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let restricted = row5::corpus(1_800_000_000);
    let (mut fours, mut wraps) = (Vec::new(), Vec::new());
    for e in restricted
        .events
        .into_iter()
        .filter(|e| restricted.restricted.contains(&e.id))
    {
        if e.kind == Kind(4) { &mut fours } else { &mut wraps }.push(e);
    }
    assert!(fours.len() >= 2 && wraps.len() >= 2);
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let open = synthetic_at(4, now_s);

    let mut rounds = Vec::new();
    for (round, kinds) in [
        ("lean", "encrypted = \"lean\"\n"),
        ("four", "encrypted = \"lean\"\n\"4\" = \"full\"\n"),
    ]
    .into_iter()
    .enumerate()
    {
        let events: Vec<Event> = [
            fours[round].clone(),
            wraps[round].clone(),
            open[2 * round].clone(),
            open[2 * round + 1].clone(),
        ]
        .into();
        let c = with_kinds(&db, &urls(&net), kinds.0, kinds.1);
        live_open(&db, &c, 1).await;
        for e in &events {
            net.publish(0, e.clone());
        }
        let ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
        wait_until("the four bodies are written", &c, || async {
            bodies(&db, &ids).await.len() == 4
        })
        .await;
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        rounds.push((events, bodies(&db, &ids).await));
    }

    for (round, (events, got)) in rounds.iter().enumerate() {
        let four = if round == 0 { "lean" } else { "full" };
        let mut want = vec![
            kept(&events[0], four),
            kept(&events[1], "lean"),
            kept(&events[2], "full"),
            kept(&events[3], "full"),
        ];
        want.sort_by_key(|w| w.0);
        let mut got = got.clone();
        got.sort_by_key(|g| g.0);
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(&want) {
            assert!(want.contains(g), "round {round}: {g:?} not in {want:?}");
            assert_eq!(g.0, w.0);
        }
        assert!(!events[0].content.is_empty() && !events[1].content.is_empty());
    }
    let tags = count(
        &db,
        "SELECT count() FROM events FINAL WHERE kind IN (4, 1059) AND length(tags) = 1",
    )
    .await;
    assert_eq!(tags, 4, "lean keeps the tags");
    assert_invariants_zero(&invariants(&db).await, "");
}
