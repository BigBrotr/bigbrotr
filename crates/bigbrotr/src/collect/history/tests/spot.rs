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
        .query("SELECT count() FROM sightings FINAL WHERE relay = ?")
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
    let user = db.user("collect");
    let grant =
        |verb: &str, to: &str| format!("{verb} SELECT ON {}.sightings {to} {user}", db.name());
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

/// Whether a session waits for a lock on `wanted` that the session of `db` holds.
async fn step_waits(db: &TempDb) -> bool {
    let n: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE relation = 'wanted'::regclass AND NOT granted",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    n > 0
}

// spot::walk_check_answered_during_a_plan_step. Property: a walk that waits for the ids of its spot check gets them
// while the runner is inside a plan step, so the bytes of its page reservation go back to the history pool however
// long that step takes. Two paged relays hold 10 events of 2023-11 each. The tap holds the check of each walk of
// 2023-11: both walks have read their pages and stand on what is left of a reservation. Then a second session takes
// `LOCK TABLE wanted`, so the plan step stops in the read of the sweep, as it stops in the load of a large window, and
// the relays stop. The test gives the checks to the stage: the history pool reads 0 while the step still waits on the
// lock. Hostile: relays that stop while a check waits. Race: the check comes while the runner is in a step. With the
// lock gone the runner writes both ends `ok` over the whole window. Source of truth: the pool's own count, against the
// bytes of each walk (`Status::credit_bytes`) while the checks wait; `pg_locks`, which says that the step waits;
// `sessions FINAL`, read with SQL of this test; docs/spec/flow.md#idle-pools (no permit is held once no relay can
// send).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn walk_check_answered_during_a_plan_step() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(10),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 2],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let walks: BTreeSet<RelayId> = relays.iter().map(|(id, _)| *id).collect();
    let wiring = Wiring {
        hold_from: walks.iter().map(|&w| (w, Trigger::Check(NOV_1))).collect(),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the check of each walk of 2023-11 held", || async {
        let t = tapped.lock().unwrap();
        let held = t.held_from.iter();
        held.filter(|(_, r)| matches!(r, Report::Checkpoint { .. }))
            .map(|(of, _)| *of)
            .collect::<BTreeSet<_>>()
            == walks
    })
    .await;

    let lock = db.postgres();
    lock.batch_execute("BEGIN; LOCK TABLE wanted IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    role.until("the plan step waits on the lock", || step_waits(&db))
        .await;
    let step = role.steps();
    drop(net);
    let pool = role.pool.clone();
    // Each relay has one session, its walk, which holds the reservation of its last page (500 events of 2,500 B) less
    // the `EOSE` of a subscription id with one digit, 13 B. The copies of the pages before go back at their
    // acknowledgement.
    let of_walks: BTreeMap<RelayId, u64> = read_actors(&role.actors)
        .iter()
        .map(|(relay, a)| (*relay, a.status().credit_bytes))
        .collect();
    let of_walk = 500 * 2_500 - 13;
    assert_eq!(of_walks, walks.iter().map(|&w| (w, of_walk)).collect());
    role.until("only the walks hold history bytes", || async {
        pool.in_use(PoolKind::History) == 2 * of_walk
    })
    .await;
    for &w in &walks {
        role.release(w);
    }
    role.until("the history pool at 0 during the step", || async {
        pool.in_use(PoolKind::History) == 0
    })
    .await;
    assert!(step_waits(&db).await, "the step ended before the reading");
    assert_eq!(role.steps(), step, "another step ran before the reading");

    lock.batch_execute("COMMIT").await.unwrap();
    role.until("both walks of 2023-11 closed", || async {
        for &w in &walks {
            if asked_november(&db, w, "req").await.is_empty() {
                return false;
            }
        }
        true
    })
    .await;
    role.stop().await;
    for &w in &walks {
        let (status, t_from, t_to, ..) = asked_november(&db, w, "req").await.remove(0);
        assert_eq!((status.as_str(), t_from, t_to), ("ok", NOV_1, DEC_1));
    }
}

// spot::walk_ends_during_the_last_plan_step. Property: a clean stop closes every session, also one whose actor
// reported its end while the runner was inside a plan step and did not read it before the stop. Eight paged relays
// hold 10 events of 2023-11 each. The tap holds the check of each walk of 2023-11; the plan step stops on `LOCK TABLE
// wanted`, as in `walk_check_answered_during_a_plan_step`; the test gives the checks to the stage, so the walks end
// while the step waits. Race: the stop is sent before the lock goes, so the runner finds the stop and the eight ends
// at the same time. Each walk has its final row, `ok` over the whole window, and no row is `open`. Source of truth:
// `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#start-stop-crash ("Clean stop": close every
// session at W; step 3: an `open` row is the sign of an unclean stop).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn walk_ends_during_the_last_plan_step() {
    const WALKS: usize = 8;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(10),
        relays: WALKS,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; WALKS],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let walks: BTreeSet<RelayId> = relays.iter().map(|(id, _)| *id).collect();
    let wiring = Wiring {
        hold_from: walks.iter().map(|&w| (w, Trigger::Check(NOV_1))).collect(),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the check of each walk of 2023-11 held", || async {
        let t = tapped.lock().unwrap();
        t.held_from
            .iter()
            .map(|(of, _)| *of)
            .collect::<BTreeSet<_>>()
            == walks
    })
    .await;
    let lock = db.postgres();
    lock.batch_execute("BEGIN; LOCK TABLE wanted IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    role.until("the plan step waits on the lock", || step_waits(&db))
        .await;
    for &w in &walks {
        role.release(w);
    }
    let november = Window {
        t_from: NOV_1,
        t_to: DEC_1,
    };
    role.until("the end of each walk given to the stage", || async {
        let t = tapped.lock().unwrap();
        walks.iter().all(|&w| t.walked.contains(&(w, november)))
    })
    .await;
    assert!(step_waits(&db).await, "the step ended before the stop");

    // The first poll of the stop sends it; the lock goes after.
    let ((), committed) = tokio::join!(role.stop(), lock.batch_execute("COMMIT"));
    committed.unwrap();
    for &w in &walks {
        let rows = asked_november(&db, w, "req").await;
        let windows: Vec<_> = rows
            .iter()
            .map(|(s, f, t, ..)| (s.as_str(), *f, *t))
            .collect();
        assert_eq!(windows, [("ok", NOV_1, DEC_1)], "relay {}", w.0);
    }
    let open: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sessions FINAL WHERE status = 'open'")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(open, 0);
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

/// 2020-01-01 00:00: the top of the window before 2020, one window of 18,262 days (`plan::month`).
const Y2020: u64 = 1_577_836_800;

// spot::known_reads_are_bounded. Property: the known ids of a window are read in at most 32 spans that follow each
// other from its bottom to its top with no gap, whatever its length, and a window of up to 32 days, as every month, is
// read by days, so a read holds the ids of one day at most. Hostile: a window up to the last second of `u64`, as a
// relay's event can name any second; an empty window and one whose top is below its bottom give no read. Source of
// truth: the calendar, by hand (2023-10 has 31 days, 2023-11 has 30; the window before 2020 is 18,262 days, 32 spans of
// 49,307,400 s).
#[test]
fn known_reads_are_bounded() {
    let cases = [
        ("before 2020", 0, Y2020, 32, 49_307_400),
        ("2023-10", OCT_1, NOV_1, 31, 86_400),
        ("2023-11", NOV_1, DEC_1, 30, 86_400),
        ("32 days", NOV_1, NOV_1 + 32 * 86_400, 32, 86_400),
        ("33 days", NOV_1, NOV_1 + 33 * 86_400, 32, 89_100),
        ("10 s", NOV_1, NOV_1 + 10, 1, 10),
        ("every second", 0, u64::MAX, 32, u64::MAX.div_ceil(32)),
        ("the last 5 s", u64::MAX - 5, u64::MAX, 1, 5),
        ("empty", NOV_1, NOV_1, 0, 0),
        ("top below bottom", DEC_1, NOV_1, 0, 0),
    ];
    for (name, t_from, t_to, reads, longest) in cases {
        let spans: Vec<Window> = read_spans(Window { t_from, t_to }).collect();
        assert_eq!(spans.len(), reads, "{name}");
        let mut at = t_from;
        for s in &spans {
            assert_eq!(s.t_from, at, "{name}: no gap");
            assert!(s.t_from < s.t_to && s.t_to - s.t_from <= longest, "{name}");
            at = s.t_to;
        }
        assert!(spans.is_empty() || at == t_to, "{name}: up to the top");
        assert_eq!(
            spans.iter().map(|s| s.t_to - s.t_from).max().unwrap_or(0),
            longest,
            "{name}"
        );
    }
}

// spot::known_set_of_wide_window. Property: the known ids of a relay in the window before 2020, which holds 18,262
// days, come from 32 reads of `sightings`, not from one read for each day, and they are the relay's own ids of the
// window, in `created_at` then id order; every id of the window enters the map. The record holds as `live` sightings
// of R: 3 events of 1970, 3 of 2000, 3 of the last 3 s of 2019 and 1 of the first second of 2020, which is outside the
// window; of X: 4 events of 2010. Oracles: `system.query_log` of ClickHouse for the reads, and the events that the
// test wrote; docs/spec/collect.md#dedupe-map (the local set of a relay: the ids it served to this installation).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn known_set_of_wide_window() {
    let db = TempDb::new().await;
    let x = elsewhere(&db).await;
    let url = canonical("wss://r.example").unwrap();
    let r = db.store().relay_id(&url, "operator").await.unwrap();
    let mut own = synthetic_at(3, 1_000);
    own.extend(synthetic_at(3, 946_684_800));
    own.extend(synthetic_at(3, Y2020 - 3));
    let outside = synthetic_at(1, Y2020);
    let others = synthetic_at(4, 1_262_304_000);
    let copies: Vec<(&Event, RelayId)> = (own.iter().chain(&outside).map(|e| (e, r)))
        .chain(others.iter().map(|e| (e, x)))
        .collect();
    sightings_by_writer_as(&db, &copies, Method::Live).await;

    let map = admit::SharedMap::default();
    let window = Window {
        t_from: 0,
        t_to: Y2020,
    };
    let set = relay_set(db.store(), &map, window, r, true).await.unwrap();

    let mut expected: Vec<(u64, EventId)> = own.iter().map(|e| (e.created_at, e.id)).collect();
    expected.sort_unstable();
    assert_eq!(set, expected);
    {
        let known = admit::read_map(&map);
        for e in own.iter().chain(&others) {
            assert!(known.known_id(&e.id).is_some(), "an id of the window");
        }
        assert!(known.known_id(&outside[0].id).is_none(), "2020-01-01");
    }
    let reads: Vec<String> = db
        .query_log(
            &format!(
                "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                 AND query_kind = 'Select' AND has(tables, '{}.sightings') \
                 AND startsWith(query, 'SELECT created_at, id, relay, src, kind')",
                db.name()
            ),
            32,
        )
        .await;
    assert_eq!(reads.len(), 32, "one read for each span, not for each day");
}
