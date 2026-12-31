//! collect's evidence for the census as a process (docs/spec/collect.md#backoff): relay text reaches the `checks` rows
//! and never a log line (docs/spec/code.md#logs, docs/spec/security.md#logs).

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::process::Stdio;

use bigbrotr_replay::Header;
use bigbrotr_replay::tap::{Play, Tap, Up};

use super::start::now_ms;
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
// 0 never sends `EOSE` and answers each live `REQ` with `CLOSED`, one of a list of kinds and one of all; relay 1 answers
// each upgrade 403 with three marked headers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn logs_hold_no_relay_bytes() {
    let closed = marker("closed");
    let (server, cf, via) = (marker("server"), marker("cf"), marker("via"));
    let db = TempDb::with_views().await;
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
    let answer = format!(r#"["CLOSED","live","auth-required: {closed}"]"#);
    let closes = Play {
        up: Box::new(move |text| {
            if text.starts_with(r#"["REQ","live","#) {
                Up::Answer(answer.clone())
            } else {
                Up::Pass(text.to_owned())
            }
        }),
        ..Play::pass()
    };
    let tap = Tap::play(net.addr(0), closes).await;
    let relays = [
        format!("ws://r0.replay.test:{}", tap.addr.port()),
        urls(&net).remove(1),
    ];
    let c = Collect::start_with(&db, &relays, &["-vv"], Stdio::null());
    // Both relays are asked again on the failure ladder, and each refusal is a row more.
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
        read >= 1 && open >= 1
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
// has a row that counts its first event, with the arrival of that event inside `[at, last_at]` and `last_at` before the
// end of the stop. The stop comes seconds after the event: when no bucket end falls between them, as in most runs, only
// the stop can have written the row (a row goes out at the end of its bucket or at the stop); else the stage wrote it
// at the bucket end, and the row holds the event either way. A plain restart that delivers again gives no second row
// for a bucket: in the bucket of the stop the row of the first process stays the only one. Source of truth: the clock
// of the test before the publish and the `first_seen` of the sighting, the two bounds of the arrival. `first_seen` is
// no arrival time: collect reads it after the last wait of the frame (docs/spec/collect.md, W), so it can be later than
// the `last_at` of the same event. docs/spec/collect.md#backoff ("at a clean stop for the bucket in progress"; one row
// per relay and bucket).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_row_at_clean_stop() {
    const BUCKET_MS: i64 = 300_000;
    let db = TempDb::with_views().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let events = recent(4);
    let (mut published_ms, mut stopped_ms) = (0, 0);
    for run in 0..2 {
        let c = live_only(&db, &urls(&net));
        live_open(&db, &c, 2).await;
        if run == 0 {
            published_ms = now_ms();
        }
        for i in 0..2 {
            net.publish(i, events[2 * run + i].clone());
        }
        wait_until("the events of the run are in the record", &c, || async {
            count(&db, "SELECT count() FROM sightings WHERE method = 'live'").await
                == u64::try_from(2 * run + 2).unwrap()
        })
        .await;
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        if run == 0 {
            stopped_ms = now_ms();
        }
    }
    let first: Vec<(u32, i64)> = db
        .clickhouse()
        .query(
            "SELECT relay, toUnixTimestamp64Milli(min(first_seen)) FROM sightings WHERE method = 'live' \
             GROUP BY relay ORDER BY relay",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(first.len(), 2);
    let bucket = |ms: i64| ms - ms.rem_euclid(BUCKET_MS);
    for (relay, seen_ms) in first {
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
        let mut buckets: Vec<i64> = rows.iter().map(|r| bucket(r.0)).collect();
        buckets.dedup();
        assert_eq!(
            buckets.len(),
            rows.len(),
            "two rows of one bucket: {rows:?}"
        );
        let row = rows
            .iter()
            .find(|r| r.0 <= seen_ms && published_ms <= r.1)
            .unwrap_or_else(|| {
                panic!("no row holds the arrival in {published_ms}..={seen_ms}: {rows:?}")
            });
        assert!(row.1 <= stopped_ms, "{row:?} {stopped_ms}");
        assert!(row.2 >= 1, "{row:?}");
    }
}
