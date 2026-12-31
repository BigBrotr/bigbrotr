//! The kinds that live lists, in a process (docs/spec/collect.md#live-filter): the record gives them, so a restart keeps
//! them. The steps of the filter on one socket are tests of `bigbrotr-net`.

use std::sync::{Arc, Mutex};

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures;
use bigbrotr_replay::tap::{Play, Tap, Up};
use bigbrotr_store::migrations::Target;

use super::history::history_env;
use super::start::now_ms;
use super::*;

/// The kinds of a live `REQ` that lists them; `None` for one of all kinds, and for every other frame.
fn listed(frame: &str) -> Option<BTreeSet<u16>> {
    let frame: serde_json::Value = serde_json::from_str(frame).unwrap();
    let live = frame[0] == "REQ" && frame[1].as_str().is_some_and(|sub| sub.starts_with("live"));
    let kinds = live.then(|| frame[2]["kinds"].as_array())??;
    Some(
        kinds
            .iter()
            .map(|k| u16::try_from(k.as_u64().unwrap()).unwrap())
            .collect(),
    )
}
/// A relay that closes with `text` each live `REQ` whose list of kinds it `refuses`, and gets every other frame.
pub(super) fn closes_lists(refuses: fn(&BTreeSet<u16>) -> bool, text: &'static str) -> Play {
    Play {
        up: Box::new(move |frame| match listed(frame) {
            Some(kinds) if refuses(&kinds) => {
                let sub = frame.split('"').nth(3).unwrap();
                Up::Answer(format!(r#"["CLOSED","{sub}","{text}"]"#))
            }
            _ => Up::Pass(frame.to_owned()),
        }),
        ..Play::pass()
    }
}

// live::new_kind_joins_the_list. Property: two kinds that no NIP names join the list of the live subscriptions after
// the record holds an event of each: one came live from a relay that refuses every list and so gets the open filter, one
// from the history of the other relay. A restart reads them from the record. The session row names the list, and
// `bb.kind_list` gives its kinds: those of the `REQ`. `relay_status` tells which filter each relay took. Of three events
// that the listing relay gets, the two of kept kinds have their live sighting, and the ephemeral one never comes.
// Source of truth: the `REQ` frames of the taps; docs/spec/collect.md#live-filter, #sessions. Hostile: the open-filter
// relay closes each list with `error: too many kinds`; a third relay closes a list that has kind 4 with
// `auth-required:`, and takes the one without the private kinds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_kind_joins_the_list() {
    const OF_LIVE: u16 = 39_123;
    const OF_HISTORY: u16 = 8_123;
    let event = |kind: u16, age_s: u64| {
        let at = u64::try_from(now_ms()).unwrap() / 1_000 - age_s;
        fixtures::signed(&fixtures::keys()[0], at, Kind(kind), Vec::new(), "x".into())
    };
    let db = TempDb::with_views().await;
    let refuses = replay(1, Vec::new(), Rate::off()).await;
    let serves = replay(1, vec![event(OF_HISTORY, 7_200)], Rate::off()).await;
    let lists = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&lists);
    let open_only = closes_lists(|_| true, "error: too many kinds");
    let first = Tap::play(refuses.addr(0), open_only).await;
    let private = replay(1, Vec::new(), Rate::off()).await;
    let no_private = closes_lists(|kinds| kinds.contains(&4), "auth-required: kind 4");
    let third = Tap::play(private.addr(0), no_private).await;
    let second = Tap::play(
        serves.addr(0),
        Play {
            up: Box::new(move |text| {
                seen.lock().unwrap().extend(listed(text));
                Up::Pass(text.to_owned())
            }),
            ..Play::pass()
        },
    )
    .await;
    let urls = [
        format!("ws://refuses.replay.test:{}", first.addr.port()),
        format!("ws://serves.replay.test:{}", second.addr.port()),
        format!("ws://private.replay.test:{}", third.addr.port()),
    ];
    let env = history_env(&db, &urls);

    let c = Collect::spawn(&env, &[], std::process::Stdio::null());
    live_open(&db, &c, 3).await;
    refuses.publish(0, event(OF_LIVE, 0));
    wait_until("the record holds both kinds", &c, || async {
        let sql =
            format!("SELECT uniqExact(kind) FROM events WHERE kind IN ({OF_LIVE}, {OF_HISTORY})");
        count(&db, &sql).await == 2
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let before = std::mem::take(&mut *lists.lock().unwrap());
    assert!(!before.is_empty());
    for list in &before {
        assert!(list.contains(&1) && !list.contains(&21_421));
        assert!(!list.contains(&OF_LIVE) && !list.contains(&OF_HISTORY));
    }

    let started = now_ms();
    let c = Collect::spawn(&env, &[], std::process::Stdio::null());
    let open = format!(
        "SELECT count() FROM sessions FINAL WHERE method = 'live' AND status = 'open' \
         AND started >= fromUnixTimestamp64Milli({started})"
    );
    wait_until("the live sessions are open again", &c, || async {
        count(&db, &open).await == 3
    })
    .await;
    let mut of_first = before[0].clone();
    of_first.extend([OF_LIVE, OF_HISTORY]);
    assert_eq!(*lists.lock().unwrap(), [of_first.clone()]);
    let target = Target {
        database: db.name().to_owned(),
        reads_threads: 1,
    };
    let named: Vec<Vec<u16>> = db
        .clickhouse_as(&db.reader().await)
        .query(&target.statement(&format!(
            "SELECT k.kinds FROM bb.session AS s INNER JOIN bb.kind_list AS k ON k.kind_list = \
             JSONExtractString(s.filter, 'listed') WHERE s.method = 'live' AND s.started >= fromUnixTimestamp64Milli({started}) ORDER BY length(k.kinds)"
        )))
        .fetch_all()
        .await
        .unwrap();
    // The list that the third relay took: the known kinds, the two new ones too, but none that is private.
    let took = private.counters(0).reqs;
    let took = took.iter().rfind(|q| q.sub == "live").unwrap();
    let took: Vec<u16> = took.filters[0]
        .kinds
        .iter()
        .flatten()
        .map(|k| k.0)
        .collect();
    let left_out: Vec<u16> = of_first
        .iter()
        .copied()
        .filter(|k| !took.contains(k))
        .collect();
    assert!(took.contains(&OF_LIVE) && took.contains(&OF_HISTORY));
    assert!(
        [4, 14, 15, 78, 1_059, 30_078]
            .iter()
            .all(|k| left_out.contains(k))
    );
    assert_eq!(took.len() + left_out.len(), of_first.len());
    assert_eq!(named, [took, of_first.into_iter().collect::<Vec<u16>>()]);
    wait_until("the tick wrote the filters", &c, || async {
        let rows = db
            .postgres()
            .query(
                "SELECT r.url, s.live_filter FROM relay_status s JOIN relay r ON r.id = s.relay ORDER BY r.url",
                &[],
            )
            .await
            .unwrap();
        let filters: Vec<Option<String>> = rows.iter().map(|r| r.get(1)).collect();
        filters == ["public", "all", "known"].map(|f| Some(f.to_owned()))
    })
    .await;
    // The ephemeral event goes out first: with the open filter it would come before the others.
    let kept = [event(1, 0), event(OF_LIVE, 1)];
    serves.publish(0, event(21_421, 0));
    for e in &kept {
        serves.publish(0, e.clone());
    }
    let of_serves = format!(
        "relay IN (SELECT id FROM relays WHERE url LIKE 'ws://serves.%') AND id IN (unhex('{}'), unhex('{}'))",
        hex::encode(kept[0].id.0),
        hex::encode(kept[1].id.0)
    );
    let live = format!("SELECT uniqExact(id) FROM sightings WHERE method = 'live' AND {of_serves}");
    wait_until("each kept event has its live sighting", &c, || async {
        count(&db, &live).await == 2
    })
    .await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let received: (u64, u64) = db
        .clickhouse()
        .query(&format!(
            "SELECT sum(found), sum(length(rejected)) FROM sessions FINAL WHERE method = 'live' \
             AND relay IN (SELECT id FROM relays WHERE url LIKE 'ws://serves.%') \
             AND started >= fromUnixTimestamp64Milli({started})"
        ))
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(received, (2, 0), "the two kept events, nothing dropped");
}
