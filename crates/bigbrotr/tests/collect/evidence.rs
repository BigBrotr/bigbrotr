//! collect's evidence for the census as a process (docs/spec/collect.md#backoff): relay text reaches the `checks` rows
//! and never a log line (docs/spec/code.md#logs, docs/spec/security.md#logs).

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::process::Stdio;

use bigbrotr_replay::Header;

use super::*;

/// A marker no log line holds by chance: 16 random hex digits after a prefix.
fn marker(prefix: &str) -> String {
    format!("{prefix}{:016x}", RandomState::new().hash_one(prefix))
}

/// The forms in which a log line could hold `text`: as it is, JSON-escaped, and hex-encoded (both cases).
fn forms(text: &str) -> Vec<String> {
    let json = serde_json::to_string(text).unwrap();
    let hex = hex::encode(text.as_bytes());
    vec![
        text.to_owned(),
        json[1..json.len() - 1].to_owned(),
        hex.clone(),
        hex.to_uppercase(),
    ]
}

// evidence::logs_hold_no_relay_bytes. Property: the text of a `CLOSED` that answers a live `REQ` and the kept headers
// of a refused upgrade reach the `checks` rows of collect (`reason_text`, `server`, `cf_mitigated`, `via`), and no log
// line of collect at its most verbose level holds them, raw, JSON-escaped or hex-encoded. Source of truth: the markers
// made here; docs/spec/census.md#check-result (the kept headers, `reason_text`); docs/spec/code.md#logs. Hostile: relay
// 0 never sends `EOSE` and answers its live `REQ` with `CLOSED`; relay 1 answers each upgrade 403 with three marked
// headers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_hold_no_relay_bytes() {
    let closed = marker("closed");
    let (server, cf, via) = (marker("server"), marker("cf"), marker("via"));
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    net.set_hostile(0, Some(Hostile::NoEose)).unwrap();
    net.set_hostile(
        1,
        Some(Hostile::Refuse(Refusal::Upgrade {
            status: 403,
            retry_after_s: None,
            headers: vec![
                (Header::Server, server.clone()),
                (Header::CfMitigated, cf.clone()),
                (Header::Via, via.clone()),
            ],
        })),
    )
    .unwrap();
    let c = Collect::start_with(&db, &urls(&net), &["-vv"], Stdio::null());
    wait_until(
        "relay 0 holds the live subscription, relay 1 refused",
        &c,
        || async { net.live_subscriptions(0) == 1 && !net.counters(1).upgrades.is_empty() },
    )
    .await;
    net.closed(0, &format!("auth-required: {closed}"));
    wait_until("both marked rows are in the record", &c, || async {
        let read = count(
            &db,
            &format!(
                "SELECT count() FROM checks WHERE type = 'read' AND method = 128 AND status = 'fail' \
                 AND reason = 'auth-required' AND reason_text = 'auth-required: {closed}'"
            ),
        )
        .await;
        let open = count(
            &db,
            &format!(
                "SELECT count() FROM checks WHERE type = 'open' AND method = 128 AND http_status = 403 \
                 AND server = '{server}' AND cf_mitigated = '{cf}' AND via = '{via}'"
            ),
        )
        .await;
        read == 1 && open >= 1
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert!(
        log.lines().any(|l| l.contains("session end")),
        "the run logs at debug level: {log}"
    );
    for (k, m) in [closed, server, cf, via].iter().enumerate() {
        for form in forms(m) {
            // The lines by number only: the failure message holds no relay byte either.
            let hit: Vec<usize> = (1..)
                .zip(log.lines())
                .filter(|(_, l)| l.contains(&form))
                .map(|(n, _)| n)
                .collect();
            assert!(
                hit.is_empty(),
                "marker {k} (a form of {} bytes) in log lines {hit:?}",
                form.len()
            );
        }
    }
}

// evidence::live_row_at_clean_stop. Property: SIGTERM inside a bucket writes the `live` row of that bucket: each relay
// has the row of the bucket of its last event, with that event inside `[at, last_at]` and `last_at` before the end of
// the stop; one row per relay and bucket. The stop comes seconds after the event, inside the minute that a row waits
// after the end of its bucket, so the stop wrote the row.
// Source of truth: the receive time of each event from its sighting; docs/spec/collect.md#backoff ("at a clean stop
// for the bucket in progress").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_row_at_clean_stop() {
    const BUCKET_MS: i64 = 300_000;
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let c = live_only(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let events = recent(2);
    for (i, e) in events.iter().enumerate() {
        net.publish(i, e.clone());
    }
    wait_until("both events are in the record", &c, || async {
        count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await == 2
    })
    .await;
    let (status, log) = c.term().await;
    let stopped_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let seen: Vec<(u32, i64)> = db
        .clickhouse()
        .query(
            "SELECT relay, toUnixTimestamp64Milli(min(first_seen)) FROM sightings WHERE method = 'live' \
             GROUP BY relay ORDER BY relay",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(seen.len(), 2);
    for (relay, received_ms) in seen {
        let rows: Vec<(i64, i64, u32)> = db
            .clickhouse()
            .query(
                "SELECT toUnixTimestamp64Milli(at), toUnixTimestamp64Milli(assumeNotNull(last_at)), \
                   assumeNotNull(events) FROM checks WHERE type = 'live' AND method = 128 AND relay = ? ORDER BY at",
            )
            .bind(relay)
            .fetch_all()
            .await
            .unwrap();
        let bucket = |ms: i64| ms - ms.rem_euclid(BUCKET_MS);
        let mut buckets: Vec<i64> = rows.iter().map(|r| bucket(r.0)).collect();
        buckets.dedup();
        assert_eq!(buckets.len(), rows.len(), "{rows:?}");
        let last = rows
            .iter()
            .find(|r| bucket(r.0) == bucket(received_ms))
            .unwrap_or_else(|| panic!("no row of the bucket of the event: {rows:?}"));
        assert!(
            last.0 <= received_ms && received_ms <= last.1 && last.1 <= stopped_ms,
            "{last:?} {received_ms} {stopped_ms}"
        );
        assert!(last.2 >= 1, "{last:?}");
    }
}
