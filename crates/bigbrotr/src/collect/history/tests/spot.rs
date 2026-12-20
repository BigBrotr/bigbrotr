//! The spot checks through the role (docs/spec/collect.md#spot-checks): collect gives the ids, the actor asks them by
//! id on the replay relay, and the verdict decides what the session covers and writes. The hostile relays are replay
//! modes; the oracles are the request log of each replay relay and the record, read with SQL of these tests.

use bigbrotr_core::Kind;
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};

use super::*;

/// A relay of the registry that no actor runs: the record holds bodies from it, so they are held elsewhere.
async fn elsewhere(db: &TempDb) -> RelayId {
    db.store()
        .relay_id(&canonical("wss://x.example").unwrap(), "operator")
        .await
        .unwrap()
}

/// The events that `Hostile::HideFromSet` leaves out: those whose id starts with an even byte (the rule of the replay
/// crate, read again here).
fn hidden(e: &Event) -> bool {
    e.id.0[0].is_multiple_of(2)
}

fn ids(events: &[&Event]) -> BTreeSet<EventId> {
    events.iter().map(|e| e.id).collect()
}

/// Every id that replay relay `i` was asked by id.
fn asked_ids(net: &bigbrotr_replay::Handle, i: usize) -> BTreeSet<EventId> {
    asked_by_id(net, i).into_iter().flatten().collect()
}

/// The closed history sessions of `relay` by `method` (`req`, `neg`) that asked 2023-11, oldest first: (status,
/// t_from, t_to, found, missing, ended in ms).
async fn asked_november(
    db: &TempDb,
    relay: RelayId,
    method: &str,
) -> Vec<(String, u64, u64, u64, u64, i64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), t_from, t_to, found, missing, toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE relay = ? AND toString(method) = ? AND status != 'open' AND JSONExtractUInt(filter, 'since') = ? \
             ORDER BY id",
        )
        .bind(relay.0)
        .bind(method)
        .bind(NOV_1)
        .fetch_all()
        .await
        .unwrap()
}

/// The sightings of `relay` by `method`.
async fn sightings_by(db: &TempDb, relay: RelayId, method: &str) -> BTreeSet<EventId> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ? AND toString(method) = ?")
        .bind(relay.0)
        .bind(method)
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .map(|h| {
            let mut id = [0; 32];
            hex::decode_to_slice(h, &mut id).unwrap();
            EventId(id)
        })
        .collect()
}

/// One signed event of 2023-11 of each kind of `kinds`, a second apart from `at`; a kind 1059 has a `p` tag, as a gift
/// wrap has.
fn of_kinds(kinds: &[u16], at: u64) -> Vec<Event> {
    let keys = fixtures::keys();
    let to = hex::encode(keys[1].x_only_public_key().0.to_byte_array());
    (at..)
        .zip(kinds)
        .map(|(at, &kind)| {
            let tags = if kind == 1059 {
                vec![vec!["p".to_owned(), to.clone()]]
            } else {
                Vec::new()
            };
            fixtures::signed(&keys[0], at, Kind(kind), tags, format!("restricted {at}"))
        })
        .collect()
}

// spot::need_sample_not_served_is_violation. Property: a NIP-77 relay that announces ids it does not serve gets no
// `neg` sighting for them. P (`Hostile::AdvertisePopular`) announces the 10 events of 2023-11, whose bodies the
// record holds from another relay, and serves none: its need sample, those 10, is asked by id 3 times and never served,
// so its session ends `violation`, covers nothing, and P has no sighting at all. V (`Hostile::Advertise`) holds and
// serves the same 10 and also announces 20 made-up ids that no `REQ` gets: its need sample passes, so each of the 10
// has its `neg` sighting on V, and the 20 made-up ids, fetched 3 times each and never served, have no sighting and end
// the session `violation` by the 1% rule (20 of 30 need ids). Hostile: both relays announce what they never serve.
// Oracles: the request log of each replay relay, `sightings` and `sessions FINAL`, read with SQL of this test; the
// rules of docs/spec/collect.md#spot-checks (the row "NIP-77 need") and #nip77 ("Unserved ids").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn need_sample_not_served_is_violation() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![
            Hostile::AdvertisePopular,
            Hostile::Advertise {
                ids: 20,
                serve: false,
            },
        ],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [p, v] = [relays[0].0, relays[1].0];
    let x = elsewhere(&db).await;
    let held: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, x)).collect();
    sightings_by_writer(&db, &held).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the NEG sessions of 2023-11 of P and V closed", || async {
        !asked_november(&db, p, "neg").await.is_empty()
            && !asked_november(&db, v, "neg").await.is_empty()
    })
    .await;
    let corpus = ids(&events.iter().collect::<Vec<_>>());
    role.until("V's neg sighting of each id", || async {
        sightings_by(&db, v, "neg").await == corpus
    })
    .await;
    let made_up = made_up(&tapped, &events);
    role.stop().await;

    let (status, t_from, t_to, ..) = asked_november(&db, p, "neg").await.remove(0);
    assert_eq!(status, "violation");
    assert_eq!(t_from, t_to, "covers nothing");
    let sighted: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sightings WHERE relay = ?")
        .bind(p.0)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(sighted, 0, "P has no sighting");
    let asked = asked_by_id(&net, 0);
    assert!(asked.len() >= 3, "{asked:?}");
    for (n, request) in asked[..3].iter().enumerate() {
        assert_eq!(request, &corpus, "need sample request {n}");
    }

    let (status, t_from, t_to, _, missing, _) = asked_november(&db, v, "neg").await.remove(0);
    assert_eq!((status.as_str(), missing), ("violation", 20));
    assert_eq!(t_from, t_to, "covers nothing");
    assert_eq!(made_up.len(), 20);
    for id in &made_up {
        assert!(sightings_of(&db, id).await.is_empty());
    }
}

// spot::have_sample_served_is_inconsistent. Property: a NIP-77 relay that serves by id an id it left out of its set
// ends `inconsistent`: its session covers nothing, its held `neg` sightings are dropped, its `wanted` rows are deleted
// and never fetched, and the `req` sightings of the bodies it served by id stay. H (`Hostile::HideFromSet`) holds 40
// events of 2023-11 and leaves those with an even first byte out of its NIP-77 set; the record holds 12 of those as
// `live` sightings of H (H's local set: its have list, all of it sampled), half of the others from another relay (need
// ids whose body is known), and none of the rest (wanted). Hostile: H hides events from its set and serves them by id.
// Race: the next session of H can want the same ids before the epoch that deletes the rows of the first commits; it
// writes them again at its own end (`neg::failed_delete_races`), so only the rows written before the end of the first
// are checked. Oracles: the request log of H, `sightings`, `wanted`
// and `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#spot-checks ("What a failed check does").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn have_sample_served_is_inconsistent() {
    let db = TempDb::new().await;
    let events = synthetic(40);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: false }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let h = relays[0].0;
    let x = elsewhere(&db).await;
    let (mut have, shown): (Vec<&Event>, Vec<&Event>) = events.iter().partition(|e| hidden(e));
    have.truncate(12);
    let (known, unknown) = shown.split_at(shown.len() / 2);
    assert!(have.len() == 12 && !known.is_empty() && !unknown.is_empty());
    // One epoch of the writer: each `live`, H's of its have ids and X's of the known need ids.
    let copies: Vec<(&Event, RelayId)> = have
        .iter()
        .map(|e| (*e, h))
        .chain(known.iter().map(|e| (*e, x)))
        .collect();
    sightings_by_writer_as(&db, &copies, Method::Live).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("H's first NEG session of 2023-11 closed", || async {
        !asked_november(&db, h, "neg").await.is_empty()
    })
    .await;
    let (status, t_from, t_to, _, _, ended_ms) = asked_november(&db, h, "neg").await.remove(0);
    assert_eq!(status, "inconsistent");
    assert_eq!(t_from, t_to, "covers nothing");
    let (have, known, unknown) = (ids(&have), ids(known), ids(unknown));
    role.until("the wanted rows of the first session deleted", || async {
        let left: i64 = db
            .postgres()
            .query_one(
                "SELECT count(*) FROM wanted WHERE relay = $1 AND at <= to_timestamp($2::bigint::float8 / 1000)",
                &[&i32::try_from(h.0).unwrap(), &ended_ms],
            )
            .await
            .unwrap()
            .get(0);
        left == 0
    })
    .await;
    role.until("a req sighting of each have id that H served", || async {
        sightings_by(&db, h, "req").await.is_superset(&have)
    })
    .await;
    role.stop().await;

    assert!(
        sightings_by(&db, h, "neg").await.is_empty(),
        "no neg sighting"
    );
    let asked = asked_ids(&net, 0);
    assert!(asked.is_superset(&have), "the have sample: all of them");
    assert!(asked.is_disjoint(&unknown), "no wanted id fetched");
    assert!(asked.is_subset(&have.union(&known).copied().collect()));
}

// spot::walk_missing_known_id_served_is_inconsistent. Property: a walk whose relay leaves out of its broad answers an
// id that it gave this installation, and still serves it by id, ends `inconsistent` and covers nothing; the bodies it
// served by id keep their `req` sightings. W (`Hostile::HideFromSet` with `broad_req`, class paged) holds 20 events of
// 2023-11 and leaves those with an even first byte out of every filter without `ids`; the record holds those as `live`
// sightings of W. The check at the end of the walk asks the missing known ids, all of them (fewer than 20), and W
// serves them. Hostile: W hides events from broad filters and serves them by id. Oracles: the request log of W,
// `sightings` and `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#spot-checks (the row "REQ walk").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn walk_missing_known_id_served_is_inconsistent() {
    let db = TempDb::new().await;
    let events = synthetic(20);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let w = relays[0].0;
    let missing: Vec<&Event> = events.iter().filter(|e| hidden(e)).collect();
    assert!(!missing.is_empty() && missing.len() <= 20);
    let on_w: Vec<(&Event, RelayId)> = missing.iter().map(|e| (*e, w)).collect();
    sightings_by_writer_as(&db, &on_w, Method::Live).await;
    let missing = ids(&missing);
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("W's first walk of 2023-11 closed", || async {
        !asked_november(&db, w, "req").await.is_empty()
    })
    .await;
    role.until(
        "a req sighting of each missing id that W served",
        || async { sightings_by(&db, w, "req").await.is_superset(&missing) },
    )
    .await;
    role.stop().await;

    let (status, t_from, t_to, ..) = asked_november(&db, w, "req").await.remove(0);
    assert_eq!(status, "inconsistent");
    assert_eq!(t_from, t_to, "covers nothing");
    // The probe can ask the newest known id of W by id too: that is one of the missing ids.
    let asked = asked_by_id(&net, 0);
    assert!(asked.contains(&missing), "{asked:?}");
    assert!(asked.iter().all(|r| r.is_subset(&missing)), "{asked:?}");
}

// spot::walk_check_unread_covers_nothing. Property: a walk whose spot check could not read the known ids of its stretch
// proves nothing there: it covers no part of that stretch or below it, and its `ok` end is written `interrupted`. W of
// `walk_missing_known_id_served_is_inconsistent` leaves out of its broad answers the ids that the record holds of it,
// so a check that reads them ends the walk `inconsistent`. The tap holds W's reports from the check of its stretch of
// 2023-11 on; with the epochs held, the test revokes SELECT on `sightings` from the user `collect` and gives the stage
// the check: the read fails, the check asks nothing, and the walk ends. With the grant back, the window is asked again
// and its check catches W. Hostile: W hides from broad filters. Restricted: the user `collect` without its read of
// `sightings`. Race: the read fails while the walk waits on its check. Oracles: `sessions FINAL`, read with SQL of this
// test; docs/spec/collect.md#spot-checks (a check passes with nothing to test only where the known ids show none) and
// the window of a walk's row, "the stretch read and checked" (`bigbrotr_net::walk::Outcome`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn walk_check_unread_covers_nothing() {
    let db = TempDb::new().await;
    let events = synthetic(20);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let w = relays[0].0;
    let missing: Vec<&Event> = events.iter().filter(|e| hidden(e)).collect();
    assert!(!missing.is_empty());
    let on_w: Vec<(&Event, RelayId)> = missing.iter().map(|e| (*e, w)).collect();
    sightings_by_writer_as(&db, &on_w, Method::Live).await;
    let wiring = Wiring {
        hold_from: vec![(w, Trigger::Check(NOV_1))],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the check of W's walk of 2023-11 held", || async {
        tapped
            .lock()
            .unwrap()
            .held_from
            .iter()
            .any(|(of, r)| *of == w && matches!(r, Report::Checkpoint { .. }))
    })
    .await;
    role.hold_chain.send_replace(true);
    let grant =
        |verb: &str, to: &str| format!("{verb} SELECT ON {}.sightings {to} collect", db.name());
    db.clickhouse()
        .query(&grant("REVOKE", "FROM"))
        .execute()
        .await
        .unwrap();
    let before = tapped.lock().unwrap().ended.len();
    role.release(w);
    role.until("W's walk of 2023-11 ended", || async {
        tapped.lock().unwrap().ended[before..]
            .iter()
            .any(|(of, _, _)| *of == w)
    })
    .await;
    db.clickhouse()
        .query(&grant("GRANT", "TO"))
        .execute()
        .await
        .unwrap();
    role.hold_chain.send_replace(false);
    role.until("a later walk of 2023-11 caught W", || async {
        asked_november(&db, w, "req").await.len() >= 2
    })
    .await;
    role.stop().await;

    let rows = asked_november(&db, w, "req").await;
    let (status, t_from, t_to, ..) = &rows[0];
    assert_eq!(status, "interrupted");
    assert_eq!(t_from, t_to, "covers nothing");
    assert_eq!(rows[1].0, "inconsistent");
}

// spot::walk_missing_known_id_gone_is_ok. Property: a known id that a walk does not return and that its relay does not
// serve by id is gone: the check passes and the walk covers its window. G (class paged) holds 10 events of 2023-11;
// the record also holds 5 other events of 2023-11 as `live` sightings of G, which G no longer has. The check at the end
// of the walk asks those 5 and none comes. Oracles: the request log of G, `sightings` and `sessions FINAL`, read with
// SQL of this test; docs/spec/collect.md#spot-checks (the row "REQ walk", and why missing known ids are sampled).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn walk_missing_known_id_gone_is_ok() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let gone = synthetic_at(5, SYNTHETIC_BASE + 86_400);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let g = relays[0].0;
    let on_g: Vec<(&Event, RelayId)> = gone.iter().map(|e| (e, g)).collect();
    sightings_by_writer_as(&db, &on_g, Method::Live).await;
    let gone = ids(&gone.iter().collect::<Vec<_>>());
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("G's walk of 2023-11 closed", || async {
        !asked_november(&db, g, "req").await.is_empty()
    })
    .await;
    role.stop().await;

    let (status, t_from, t_to, ..) = asked_november(&db, g, "req").await.remove(0);
    assert_eq!((status.as_str(), t_from, t_to), ("ok", NOV_1, DEC_1));
    assert!(
        asked_by_id(&net, 0).contains(&gone),
        "the check asked the 5"
    );
    assert!(sightings_by(&db, g, "req").await.is_disjoint(&gone));
}

// spot::restricted_never_sampled, anonymous sessions. Property: no id of a kind of the restricted set (4, 78, 1059,
// 30078) is put into a sample, a relay that keeps them from an anonymous reader still ends its sessions `ok`, and no
// absence is claimed for them. Two `Hostile::AuthorOnly` relays, one NIP-77 and one paged, hold 6 events of 2023-11 and
// 8 of the restricted kinds, which they serve only to a party after AUTH. The record holds 4 of the 8 and 3 events that
// neither relay has as `live` sightings of each relay and of X, a relay with no actor, and the other 4 from X only,
// with one event of kind 1 that neither relay has. So the have list of the NIP-77 session and the missing known ids of
// the walk hold the 4 and the 3: each sample asks the 3 only. The other 4 are held elsewhere: their sample comes with
// the store reads of #1879, and `bb.presence` answers none of them `absent` on either relay, while it answers the event
// of kind 1 `absent` (the control: both windows are covered). Restricted: the sessions are anonymous, and the relays
// keep the 8 from them. Oracles: the request log of each replay relay, `sessions FINAL` and `bb.presence`, read with
// SQL of this test; the kinds of docs/spec/collect.md#restricted written out here, not the constant of `core`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restricted_never_sampled() {
    let db = TempDb::new().await;
    let own = of_kinds(&[4, 78, 1059, 30078], SYNTHETIC_BASE - 3_600);
    let elsewhere_only = of_kinds(&[4, 78, 1059, 30078], SYNTHETIC_BASE - 7_200);
    let gone = synthetic_at(3, SYNTHETIC_BASE + 86_400);
    let control = of_kinds(&[1], SYNTHETIC_BASE - 10_800).remove(0);
    let corpus: Vec<Event> = synthetic(6)
        .into_iter()
        .chain(own.iter().cloned())
        .chain(elsewhere_only.iter().cloned())
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthorOnly, Hostile::AuthorOnly],
        classes: vec![ReplayClass::Nip77(Nip77::default()), ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [n, p] = [relays[0].0, relays[1].0];
    let x = elsewhere(&db).await;
    let held: Vec<(&Event, RelayId)> = own
        .iter()
        .chain(&gone)
        .flat_map(|e| [(e, n), (e, p), (e, x)])
        .chain(elsewhere_only.iter().chain([&control]).map(|e| (e, x)))
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("both sessions of 2023-11 closed", || async {
        !asked_november(&db, n, "neg").await.is_empty()
            && !asked_november(&db, p, "req").await.is_empty()
    })
    .await;
    role.stop().await;

    let restricted: BTreeSet<EventId> = own.iter().chain(&elsewhere_only).map(|e| e.id).collect();
    let gone = ids(&gone.iter().collect::<Vec<_>>());
    for (i, relay, method) in [(0, n, "neg"), (1, p, "req")] {
        let (status, t_from, t_to, ..) = asked_november(&db, relay, method).await.remove(0);
        assert_eq!(
            (status.as_str(), t_from, t_to),
            ("ok", NOV_1, DEC_1),
            "{method}"
        );
        let asked = asked_ids(&net, i);
        assert!(
            asked.is_disjoint(&restricted),
            "{method}: a restricted id asked"
        );
        assert!(asked.is_superset(&gone), "{method}: the 3 others asked");
        for e in &elsewhere_only {
            let answer = super::neg::presence(&db, &relays[i].1, &e.id).await;
            assert_ne!(answer, "absent", "{method}: kind {}", e.kind.0);
        }
        let answer = super::neg::presence(&db, &relays[i].1, &control.id).await;
        assert_eq!(answer, "absent", "{method}: the control");
    }
}
