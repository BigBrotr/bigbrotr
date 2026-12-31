//! Step 4 of the probe through the role (docs/spec/collect.md#class): the ids that it asks, and what the flag
//! `broad filters refused` stops. The record is read with SQL of this file, the requests from the log of each relay.

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures;

use super::*;

// probe::broad_filters_refused. Property: a relay that answers every broad filter with an empty `EOSE` and serves by
// id gets the flag `broad filters refused`, and with it no live subscription and no walk, both when this installation
// holds an id that the relay gave and on a fresh database for that relay. X gave 5 events of 2 h before the plan's first
// instant, one of a day after it, so younger than now − 1 h, and one of a restricted kind. F gave nothing and is asked the
// 5 alone; K gave one event of 2023-11 and is asked that one and the 5, as it can have deleted its own.
// Hostile: both relays claim to be empty (`Hostile::EmptyAnswer`, as nostr-rs-relay with `limit_scrapers`). Oracles:
// the flag and the sessions by SQL; the requests and the live subscriptions that each replay relay counted;
// docs/spec/collect.md#class (step 4: an id that the relay gave, and at most 20 ids held elsewhere of the last 24 h, at
// most now − 1 h).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn broad_filters_refused() {
    let db = TempDb::new().await;
    let known = synthetic(1);
    let recent = synthetic_at(5, START_S - 7_200);
    let young = synthetic_at(1, START_S + 86_400);
    let key = &fixtures::keys()[0];
    let restricted = fixtures::signed(
        key,
        START_S - 7_000,
        Kind(30_078),
        Vec::new(),
        String::new(),
    );
    let corpus = known
        .iter()
        .chain(&recent)
        .chain(&young)
        .chain([&restricted])
        .cloned()
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::EmptyAnswer; 2],
        classes: vec![ReplayClass::Paged; 2],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [k, f] = [relays[0].0, relays[1].0];
    let x = db
        .store()
        .relay_id(&canonical("wss://x.example").unwrap(), "operator")
        .await
        .unwrap();
    let held: Vec<(&Event, RelayId)> = recent
        .iter()
        .chain(&young)
        .chain([&restricted])
        .map(|e| (e, x))
        .chain([(&known[0], k)])
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("both relays flagged, with no live subscription", || async {
        let flagged: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM relay_status WHERE broad_filters_refused",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        flagged == 2 && (0..2).all(|i| net.live_subscriptions(i) == 0)
    })
    .await;
    assert_eq!(role.spots(SpotKind::Probe, SpotResult::Failed), 2);
    assert_eq!(role.spots(SpotKind::Probe, SpotResult::Passed), 0);
    asks::steps_on(&mut role, 10).await;
    assert!((0..2).all(|i| net.live_subscriptions(i) == 0));
    role.stop().await;

    let recent: BTreeSet<EventId> = recent.iter().map(|e| e.id).collect();
    let own = recent.iter().copied().chain([known[0].id]).collect();
    assert_eq!(asked_by_id(&net, 0), [own]);
    assert_eq!(asked_by_id(&net, 1), [recent]);
    let history: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions FINAL WHERE relay IN ? AND method IN ('req', 'neg')")
        .bind([k.0, f.0])
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(history, 0, "no walk");
}

// probe::a_start_asks_the_record_once (docs/spec/collect.md#probe-ids). Property: at a start at which every relay is due for
// its probe, the statements that read `sightings` are as many with twelve relays as with two, and step 4 asks each relay an
// id that it gave here itself. Source of truth: `system.query_log`; the requests by id of each replay relay, which answers
// every broad filter with an empty `EOSE` (`Hostile::EmptyAnswer`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_asks_the_record_once() {
    let mut reads = Vec::new();
    for n in [2, 12] {
        let db = TempDb::new().await;
        let corpus = synthetic(n);
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus: corpus.clone(),
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::EmptyAnswer; n],
            classes: vec![ReplayClass::Paged; n],
            served_log: None,
        })
        .await
        .unwrap();
        let relays = relays(&db, &net).await;
        let given: Vec<(&Event, RelayId)> =
            corpus.iter().zip(&relays).map(|(e, r)| (e, r.0)).collect();
        sightings_by_writer(&db, &given).await;
        let wiring = Wiring {
            step_s: 1,
            ..Wiring::default()
        };
        let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
        for (relay, _) in &relays {
            role.until("the probe of each relay", || async {
                matches!(probe_row(&db, *relay).await, Some((Some(_), Some(_))))
            })
            .await;
        }
        role.stop().await;
        for (i, (e, _)) in given.iter().enumerate() {
            let asked = asked_by_id(&net, i);
            assert_eq!(asked.first(), Some(&BTreeSet::from([e.id])), "{n}: {i}");
        }
        let sql = "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                   AND query_kind = 'Select' AND position(query, 'FROM sightings') > 0";
        reads.push(db.query_log::<String>(sql, 1).await);
    }
    assert_eq!(reads[0].len(), reads[1].len(), "{reads:#?}");
}
