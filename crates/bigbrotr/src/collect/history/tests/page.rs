//! What an answer shorter than the page says of the archive (docs/spec/collect.md#page, "The saturated second"): no
//! window counts as covered while the relay shows an event of it that the archive does not hold, but for a second that
//! the session names.

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures;

use super::asks::{steps_on, write_class};
use super::*;

/// One paged replay relay with `corpus` behind a tap that leaves out of its answers the events that `left_out` names
/// by their id, and history down to 2023-11: the closed sessions that asked 2023-11, by status, covered window and named
/// seconds, the events of the relay in the archive, and whether its row says that it leaves events out of its answers.
async fn archive_of_november(
    corpus: Vec<Event>,
    hostile: Hostile,
    left_out: fn(&str) -> bool,
) -> (Vec<(String, u64, u64, String)>, BTreeSet<String>, bool) {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 0,
        rate: Rate::off(),
        hostile: vec![hostile],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let play = Play {
        down: Box::new(move |text| {
            let id = text.split_once(r#""id":""#).map(|(_, id)| id);
            let out = text.starts_with(r#"["EVENT""#) && id.is_some_and(left_out);
            (!out).then(|| text.to_owned())
        }),
        ..Play::pass()
    };
    let port = Tap::play(net.addr(0), play).await.addr.port();
    let url = canonical(&format!("ws://r{port}.replay.test:{port}")).unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    write_class(&db, relay, Class::Paged).await;
    let of_november = || async {
        let rows: Vec<(String, u64, u64, String)> = db
            .clickhouse()
            .query(
                "SELECT toString(status), t_from, t_to, JSONExtractRaw(filter, 'saturated') FROM sessions FINAL \
                 WHERE relay = ? AND method = 'req' AND status != 'open' AND JSONExtractUInt(filter, 'since') = ? \
                 ORDER BY id",
            )
            .bind(relay.0)
            .bind(NOV_1)
            .fetch_all()
            .await
            .unwrap();
        rows
    };
    let mut role = Role::start(&db, &[(relay, url)], NOV_1).await;
    role.until("the end of 2023-11", || async {
        !of_november().await.is_empty()
    })
    .await;
    steps_on(&mut role, 20).await;
    role.tick_rows(&db).await;
    role.stop().await;
    let sql = "SELECT leaves_out_at IS NOT NULL FROM relay_status WHERE relay = $1";
    let id = i32::try_from(relay.0).unwrap();
    let row = db.postgres().query_one(sql, &[&id]).await.unwrap();
    (of_november().await, sighted(&db, relay).await, row.get(0))
}

// page::left_out_events_end_no_window. Property: a relay that reads its `limit` of events first and then leaves some out
// of the answer (messages for others, expired events) gives short pages of many sizes. Every event that it shows is in
// the archive when 2023-11 counts as covered, and its row says what it does. Hostile: the tap leaves out half of 3,000
// events, by their ids. A page that follows each short answer down comes to 1, where the next event left out gives an
// empty page: `ok`, all of 2023-11 covered, and 544 of 1,490 events lost. Sources of truth: the corpus; `sessions FINAL`
// and `sightings`; docs/spec/collect.md#leaves-out and #req-walk, rule 4.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn left_out_events_end_no_window() {
    fn left_out(id: &str) -> bool {
        id.starts_with(['1', '3', '5', '7', '9', 'b', 'd', 'f'])
    }
    let corpus = synthetic_at(3_000, NOV_1 + 10 * 86_400);
    let shown: BTreeSet<String> = hex_ids(&corpus)
        .into_iter()
        .filter(|id| !left_out(id))
        .collect();
    assert!(shown.len() > 1_400 && shown.len() < 1_600);
    let cap = Hostile::PageCap { events: 500 };
    let (sessions, archive, is_known) = Box::pin(archive_of_november(corpus, cap, left_out)).await;
    assert!(is_known);
    let lost = shown.difference(&archive).count();
    assert_eq!(lost, 0, "of {} events: {sessions:?}", shown.len());
    assert_eq!(sessions, [("ok".into(), NOV_1, DEC_1, String::new())]);
}

// page::last_second_is_read_or_named. Property: 400 events of one second, of two kinds, are all that a relay holds in
// 2023-11, and it cuts each answer at 300: all 400 are in the archive, and the session names the second, as the relay can
// hold other kinds there. With one page and nothing below it, no answer shows the cut: a walk that takes the second as
// complete ends `ok`, all of 2023-11 covered, with 100 events lost. Hostile: the cut, below the page of 500. Sources of
// truth: the corpus; `sessions FINAL` and `sightings`; docs/spec/collect.md#req-walk ("The saturated second").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn last_second_is_read_or_named() {
    let at = NOV_1 + 10 * 86_400;
    let keys = fixtures::keys();
    let of_kind = |kind| {
        let keys = &keys;
        (0..200).map(move |n| {
            fixtures::signed(&keys[0], at, Kind(kind), Vec::new(), format!("{kind} {n}"))
        })
    };
    let corpus: Vec<Event> = of_kind(1).chain(of_kind(7)).collect();
    let held = hex_ids(&corpus);
    let cap = Hostile::PageCap { events: 300 };
    let (sessions, archive, leaves_out) =
        Box::pin(archive_of_november(corpus, cap, |_| false)).await;
    assert!(!leaves_out);
    let lost = held.difference(&archive).count();
    assert_eq!(lost, 0, "of {} events: {sessions:?}", held.len());
    let [(status, t_from, t_to, named)] = &sessions[..] else {
        panic!("one session of 2023-11: {sessions:?}");
    };
    assert_eq!(
        (status.as_str(), *t_from, *t_to),
        ("saturated", NOV_1, DEC_1)
    );
    assert!(named.contains(&at.to_string()), "{named}");
}
