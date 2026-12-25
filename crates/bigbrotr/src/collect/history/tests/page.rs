//! What an answer shorter than the page says of the archive (docs/spec/collect.md#page, "The saturated second"): no
//! window counts as covered while the relay shows an event of it that the archive does not hold, but for a second that
//! the session names.

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures;

use super::asks::write_class;
use super::*;

/// One paged replay relay with `corpus` behind a tap that leaves out of its answers the events that `left_out` names
/// by their id, and history down to 2023-11: the closed sessions that asked 2023-11, by status, covered window and named
/// seconds, and the events of the relay in the archive.
async fn archive_of_november(
    corpus: Vec<Event>,
    hostile: Hostile,
    left_out: fn(&str) -> bool,
) -> (Vec<(String, u64, u64, String)>, BTreeSet<String>) {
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
    role.stop().await;
    (of_november().await, sighted(&db, relay).await)
}

// page::left_out_events_end_no_window. Property: a relay that reads its `limit` of events first and then leaves some out
// of the answer (messages for others, expired events) gives short pages of many sizes. Every event that it shows is in
// the archive when 2023-11 counts as covered. Hostile: the tap leaves out half of 3,000 events, by their ids. A page that
// follows each short answer down comes to 1, where the next event left out gives an empty page, which ends the walk:
// `ok`, all of 2023-11 covered, and 544 of 1,490 events lost. Sources of truth: the corpus; `sessions FINAL` and
// `sightings`; docs/spec/collect.md#req-walk, rules 3 and 4.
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
    let (sessions, archive) = Box::pin(archive_of_november(corpus, cap, left_out)).await;
    let lost = shown.difference(&archive).count();
    assert_eq!(lost, 0, "of {} events: {sessions:?}", shown.len());
    assert_eq!(sessions, [("ok".into(), NOV_1, DEC_1, String::new())]);
}
