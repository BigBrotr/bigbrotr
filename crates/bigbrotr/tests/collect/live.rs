//! The kinds that live lists, in a process (docs/spec/collect.md#live-filter): the record gives them, so a restart keeps
//! them. The steps of the filter on one socket are tests of `bigbrotr-net`.

use std::sync::{Arc, Mutex};

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures;
use bigbrotr_replay::tap::{Play, Tap, Up};
use bigbrotr_store::migrations::Target;

use super::common::role::{health, listening, nothing_proven};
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
    let db = TempDb::new().await;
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

// live::an_empty_relay_is_no_fault. Property: a relay that never got an event is a normal one, for as long as it has none.
// Collect is ready, counts the relay as live, writes no row that covers its time, and leaves nothing that `doctor` finds;
// `status` has no `NothingLive`. The same after a restart, where the gap goes on from the first second of the first run, as
// nobody read that time. Its first event then is stored once, one live session starts with it, and the gap ends. Source of truth: the
// `REQ`s that the relay got, the rows by SQL; docs/spec/collect.md#live-proof.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_relay_is_no_fault() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let env = history_env(&db, &urls(&net));
    nothing_proven(&db);
    let live = "SELECT count() FROM sessions FINAL WHERE method = 'live' AND ended > started";
    // The second recovery of a socket is `gap-1`.
    let gap = |r: &bigbrotr_replay::Req| r.sub.starts_with("gap").then(|| r.filters[0].since)?;
    let gaps = || -> Vec<u64> { net.counters(0).reqs.iter().filter_map(gap).collect() };

    for start in 0..2 {
        let before = now_ms();
        let c = Collect::spawn(&env, &[], std::process::Stdio::null());
        let at = listening(&c).await;
        wait_until("collect counts it as live", &c, || async {
            let mut status = std::process::Command::new(env!("CARGO_BIN_EXE_bigbrotr"));
            let status = status.args(["status", "--json"]).env_clear();
            let out = status.envs(env.iter().cloned()).output().unwrap();
            let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert!(!doc.to_string().contains("NothingLive"), "{doc}");
            doc["roles"]["collect"]["relays"]["live"] == 1
                && doc["roles"]["collect"]["since_ms"]
                    .as_i64()
                    .is_some_and(|at| at >= before)
        })
        .await;
        let probed = "SELECT count(*) FROM relay_status \
                      WHERE class IS NOT NULL AND broad_filters_refused IS NULL";
        wait_until("its probe found no event", &c, || async {
            let row = db.postgres().query_one(probed, &[]).await.unwrap();
            row.get::<_, i64>(0) == 1
        })
        .await;
        assert_eq!(health("collect", at), (Some(0), String::new()));
        assert_eq!(count(&db, live).await, 0);
        let ids = relay_ids(&db, &net).await;
        if start == 0 {
            assert_eq!((gaps(), live_pos(&db, &ids).await), (vec![], vec![None]));
        } else {
            wait_until("the recovery asks", &c, || async { gaps().len() == 1 }).await;
            let pos = live_pos(&db, &ids).await[0];
            assert!(pos.is_some_and(|at| at < before), "{pos:?} {before}");
            let at = u64::try_from(now_ms()).unwrap() / 1_000;
            let key = &fixtures::keys()[0];
            net.publish(
                0,
                fixtures::signed(key, at, Kind(1), Vec::new(), "first".into()),
            );
            live_open(&db, &c, 1).await;
            wait_until("the event is stored and the gap ends", &c, || async {
                count(&db, "SELECT count() FROM events").await == 1
                    && live_pos(&db, &ids).await == [None]
            })
            .await;
            let gaps = gaps();
            assert!(matches!(gaps[..], [a, b] if a == b), "{gaps:?}");
        }
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        assert_doctor_zero(&db);
        if start == 0 {
            let pos = live_pos(&db, &ids).await[0];
            let first = before..now_ms();
            assert!(
                pos.is_some_and(|at| first.contains(&at)),
                "{pos:?} {first:?}"
            );
        }
    }
    let one = format!("{live} AND status = 'ok' AND found = 1");
    assert_eq!((count(&db, live).await, count(&db, &one).await), (1, 1));
}

// live::a_refusal_is_no_proof. Property: a relay whose last probe found that it refuses broad filters, and whose next one has
// no id to ask, as after a stop of more than a day, is asked live again, and no live session covers its time: nothing says
// that it answers. Source of truth: the live subscription that the relay holds, the rows by SQL;
// docs/spec/collect.md#live-proof. Hostile: the relay answers each broad filter with an empty `EOSE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_is_no_proof() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    net.set_hostile(0, Some(Hostile::EmptyAnswer)).unwrap();
    let env = history_env(&db, &urls(&net));
    nothing_proven(&db);
    let probed = "SELECT count(*) FROM relay_status WHERE class IS NOT NULL AND broad_filters_refused IS NULL \
                  AND probed_at > now() - interval '1 day'";
    for start in 0..2 {
        let c = Collect::spawn(&env, &[], std::process::Stdio::null());
        listening(&c).await;
        wait_until("its probe had no id to ask", &c, || async {
            let row = db.postgres().query_one(probed, &[]).await.unwrap();
            row.get::<_, i64>(0) == 1
        })
        .await;
        wait_until("live asks it", &c, || async {
            net.live_subscriptions(0) == 1
        })
        .await;
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(0), "log:\n{log}");
        let live = "SELECT count() FROM sessions FINAL WHERE method = 'live' AND ended > started";
        assert_eq!(count(&db, live).await, 0, "start {start}");
        db.postgres_now(
            "UPDATE relay_status SET broad_filters_refused = true, probed_at = now() - interval '8 days', \
             probe_again_at = NULL",
        );
    }
}
