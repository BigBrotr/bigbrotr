//! How far back history is on one relay, in the same words on every surface (docs/spec/api.md#res-relay).

use bigbrotr_store::testkit::TempDb;
use serde_json::Value;

use super::one_count::{Surfaces, words};
use super::record::{self, DAY, HOUR, R};

const URL: &str = "wss://relay.example.com";

/// What collect says of the relay, at its tick `ms` ago.
async fn said(db: &TempDb, state: &str, ago: i64) {
    let at = record::now_ms() - ago;
    let sql = format!(
        "INSERT INTO relay_status (relay, at, socket, attempts, history) VALUES (1, now(), 'connected', 0, '{state}') \
         ON CONFLICT (relay) DO UPDATE SET history = EXCLUDED.history; \
         UPDATE governor SET stages = jsonb_set(stages, '{{collect}}', '{{\"at_ms\": {at}}}')"
    );
    record::pg(db, &sql).await;
}

/// The text of each surface that says how far the history of the relay is.
fn texts(surfaces: &Surfaces) -> Vec<(&'static str, String)> {
    let path = "/relays/wss/relay.example.com";
    let compare = format!("/relays/compare?r={URL}&r=wss://quiet.example.com");
    let of_page = |path: &str| words(&surfaces.served(path));
    vec![
        ("/relays", of_page("/relays")),
        ("the relay", of_page(path)),
        (
            "its collection",
            of_page(&format!("{path}?view=collection")),
        ),
        ("the comparison", of_page(&compare)),
        ("/coverage", of_page("/coverage?by=relay")),
        ("relay show", surfaces.run(&["relay", "show", URL]).1),
        ("coverage", surfaces.run(&["coverage", "--relay", URL]).1),
    ]
}

/// The object of each document that says it.
fn objects(surfaces: &Surfaces) -> [(&'static str, Value); 3] {
    let served = |path: &str| -> Value { serde_json::from_str(&surfaces.served(path)).unwrap() };
    let list = served("/v1/relays?scope=collected");
    let relay = served("/v1/relays/wss/relay.example.com");
    let coverage = served(&format!("/v1/coverage?relay={URL}"));
    [
        ("the list", list["items"][0]["history"].clone()),
        ("the relay", relay["collection"]["history"].clone()),
        ("the coverage", coverage["items"][0]["history"].clone()),
    ]
}

/// Property: a relay whose newest month is read and whose older ones are not is called complete by no surface. The
/// list, the page of the relay and its tab, the comparison, the coverage, the commands and the documents say how far back
/// it is and that it goes on; with no collect that it stopped, with the day; with nothing left that it is all, and with a
/// hole never that. A number that rests on an older month has no relay that covered it. Hostile: the one session has no
/// hole, so each share of what was asked is 1; and a session of old profiles and lists alone went down to the first
/// second. Source of truth: the sessions and the states written here, and the calendar.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_history_that_goes_on_is_complete_nowhere() {
    let db = record::database().await;
    let now = record::now_ms();
    let relays = [
        R::active(1, URL, 1, "up"),
        R::active(2, "wss://quiet.example.com", 2, "up"),
    ];
    record::registry(&db, &relays, now).await;
    super::conformance::tick(&db).await;
    let ch = async |sql: &str| record::ch(&db, sql).await;
    // since = "all"
    ch(
        "INSERT INTO config_log (at, provenance, levels, since) VALUES \
        (fromUnixTimestamp64Milli(1), 'all', '{\"default\":\"full\"}', 0)",
    )
    .await;
    let second = |ms: i64| u64::try_from(ms / 1000).unwrap();
    let (from, to) = (second(now - 20 * DAY), second(now - 10 * 60_000));
    record::session(&db, 1, 1, (from, to), now - HOUR / 2).await;
    // `since` was a day before it was "all"
    ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, found, missing, status) \
         VALUES (3, 1, 'anon', 'req', '{{\"since\":0,\"until\":{},\"kept\":[[0,0],[3,3],[62,62],[10002,10002]],\"present\":true}}', \
                 0, {from}, fromUnixTimestamp64Milli({at}), fromUnixTimestamp64Milli({at}), 5, 0, 'ok')",
        from - 1,
        at = now - HOUR / 2
    ))
    .await;
    // an event of three years ago, which live brought: the relay could have held events of every month since
    let first = second(now - 1_100 * DAY);
    let yesterday = now / DAY - 1;
    ch(&format!(
        "INSERT INTO relay_span VALUES (1, {first}, {to}, now64(3), now64(3))"
    ))
    .await;
    ch(&format!(
        "INSERT INTO relay_day (relay, day, ins, n) VALUES (1, {}, {yesterday}, 5)",
        first / 86_400
    ))
    .await;
    ch(&format!(
        "INSERT INTO kind_day VALUES ({}, 1, {yesterday}, 5, 50, 0)",
        first / 86_400
    ))
    .await;
    let month = |second: u64| record::date(i64::try_from(second).unwrap() * 1000)[..7].to_owned();
    let of_span = format!("[({from}, {to}, [])], [], []");
    ch(&format!(
        "INSERT INTO coverage_span VALUES (1, 'anon', 'req', {of_span}, {yesterday})"
    ))
    .await;
    record::closed(&db, u64::try_from(yesterday).unwrap()).await;
    // `serve` looks at the tick at most once in 10 s (docs/spec/api.md#kept), so each state has one that saw no other
    let check = async |state: &str, wanted: &str, never: &[&str]| {
        let surfaces = Surfaces::new(&db).await;
        for (surface, text) in texts(&surfaces) {
            assert!(
                text.contains(wanted),
                "{surface} does not say {wanted}: {text}"
            );
            // a share says of what it is, and it stands beside the words
            let of_asked = ["Covered of the asked time", "COVERED OF ASKED"];
            let is_of_asked = of_asked.iter().any(|head| text.contains(head));
            for never in never.iter().filter(|n| !is_of_asked || !n.ends_with('%')) {
                assert!(!text.contains(never), "{surface} says {never}: {text}");
            }
        }
        for (document, object) in objects(&surfaces) {
            assert_eq!(object["state"], state, "{document}: {object}");
            // no share of it that reads as the whole
            let numbers = object.as_object().unwrap().values();
            assert!(
                !numbers.into_iter().any(|v| *v == 1.0),
                "{document}: {object}"
            );
        }
        surfaces
    };

    let back = format!("back to {}", month(from));
    said(&db, "asking", 0).await;
    let complete = [
        "all of it",
        "all that is asked",
        "100.0 %",
        "100 %",
        "100.0%",
    ];
    let surfaces = check("asking", &back, &complete).await;
    for (surface, text) in texts(&surfaces) {
        assert!(text.contains("still asking"), "{surface}: {text}");
    }
    // the count and the statistic of an older month say that no relay covered it
    let (t0, t1) = (first, first + 86_400);
    let count = surfaces.served(&format!("/v1/events/count?since={t0}&until={t1}"));
    let count: Value = serde_json::from_str(&count).unwrap();
    assert_eq!(count["coverage"]["relays_covered"], 0, "{count}");
    assert_eq!(count["coverage"]["low_coverage"], true, "{count}");
    let old = month(first);
    let stats = surfaces.served(&format!(
        "/v1/stats/events?period=month&since={old}&until={old}"
    ));
    let stats: Value = serde_json::from_str(&stats).unwrap();
    let [covered] = &stats["coverage"].as_array().unwrap()[..] else {
        panic!("not one month: {stats}");
    };
    assert_eq!(covered["relays_covered"], 0, "{stats}");
    assert_eq!(covered["low_coverage"], true, "{stats}");
    drop(surfaces);

    said(&db, "asking", 2 * DAY).await;
    let stopped = format!("stopped, as of {}", record::date(now - 2 * DAY));
    check(
        "stopped",
        &stopped,
        &[&complete[..], &["still asking"]].concat(),
    )
    .await;

    said(&db, "refused_auth", 0).await;
    check(
        "refused_auth",
        "the relay asks for a login for the rest",
        &complete,
    )
    .await;

    // the walk came to its end
    let whole = |id: u64, to: u64| record::session(&db, id, 1, (0, to), now - HOUR / 4);
    whole(2, from).await;
    said(&db, "done", 0).await;
    check(
        "done",
        &format!("all of it, from {old}"),
        &["still asking", "back to"],
    )
    .await;
}
