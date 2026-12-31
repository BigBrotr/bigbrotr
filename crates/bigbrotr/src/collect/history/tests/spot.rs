//! The spot checks through the role (docs/spec/collect.md#spot-checks): collect gives the ids, the actor asks them by
//! id on the replay relay, and the verdict decides what the session covers and writes. The hostile relays are replay
//! modes; the oracles are the request log of each replay relay and the record, read with SQL of these tests.

use bigbrotr_core::nip19::Input;
use bigbrotr_core::policy::BELOW_SINCE;
use bigbrotr_core::sign::Signer;
use bigbrotr_core::{Access, Kind, clock};
use bigbrotr_net::actor::Fit;
use bigbrotr_replay::fixtures::{self, SYNTHETIC_BASE};
use bigbrotr_store::coverage::{Given, GivenBefore};
use bigbrotr_store::lookup;

use super::super::super::elsewhere::Elsewhere;
use super::super::super::scheduler::samples::Known;
use super::super::super::spot::{AskedKinds, Named, Stretch};
use super::super::Checker;
use super::asks::{steps_on, write_class};
use super::relays::live_sessions;
use super::samples::{fronted, one_each, samples_of};
use super::*;

/// A relay of the registry that no actor runs: the record holds bodies from it, so they are held elsewhere.
pub(super) async fn elsewhere(db: &TempDb) -> RelayId {
    registered(db, "wss://x.example").await
}

async fn registered(db: &TempDb, url: &str) -> RelayId {
    let url = canonical(url).unwrap();
    db.store().relay_id(&url, "operator").await.unwrap()
}

/// The events that `Hostile::HideFromSet` leaves out: those whose id starts with an even byte (the rule of the replay
/// crate, read again here).
pub(super) fn hidden(e: &Event) -> bool {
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
pub(super) async fn asked_november(
    db: &TempDb,
    relay: RelayId,
    method: &str,
) -> Vec<(String, u64, u64, u64, u64, i64)> {
    asked_at(db, relay, method, NOV_1).await
}

/// `asked_november` of the sessions that asked the second `at`.
pub(super) async fn asked_at(
    db: &TempDb,
    relay: RelayId,
    method: &str,
    at: u64,
) -> Vec<(String, u64, u64, u64, u64, i64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), t_from, t_to, found, missing, toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE relay = ? AND toString(method) = ? AND status != 'open' \
             AND JSONExtractUInt(filter, 'since') <= ? AND JSONExtractUInt(filter, 'until') >= ? ORDER BY id",
        )
        .bind(relay.0)
        .bind(method)
        .bind(at)
        .bind(at)
        .fetch_all()
        .await
        .unwrap()
}

/// The sightings of `relay` by `method`.
pub(super) async fn sightings_by(db: &TempDb, relay: RelayId, method: &str) -> BTreeSet<EventId> {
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
pub(super) fn of_kinds(kinds: &[u16], at: u64) -> Vec<Event> {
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

// spot::failed_need_sample_asks_on. Property: a need id with a known body that its announcer does not serve gets no
// `neg` sighting and counts in `missing`, also when the sample of 20 did not hold it; by the 1% rule they make the
// session fail or not. The record holds the 25 events of 2023-11 from another relay. P
// (`Hostile::AdvertisePopular`) announces them and serves none: 10 or more of its sample fail, so it asks no more than
// the sample, 3 times, and its session ends `violation` with no sighting at all, as another relay has the bodies. W
// (`Hostile::Withhold`) serves 19 of them: at least one of its 6 others is in the sample, so it asks the 5 ids left over
// too, finds all 6, ends `ok` with `missing` 6 (fewer than 10) and has a `neg` sighting of each of the 19. V
// (`Hostile::Advertise`) serves the 25 and also announces 20 made-up ids: the 20, asked 3 times each and never served,
// end its session `interrupted`, as the first of the relay (20 of 45 ids), with no `neg` sighting. Hostile: the three announce what they never
// serve. Oracles: the request log of each replay relay, `sightings` and `sessions FINAL`, read with SQL of this test; the
// rules of docs/spec/collect.md#spot-checks and #nip77 ("Unserved ids").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_need_sample_asks_on() {
    let db = TempDb::new().await;
    let events = synthetic(25);
    // The newest six: the relay shows the oldest one that it names when it is asked for the end of its set.
    let mut by_time = events.clone();
    by_time.sort_by_key(|e| e.created_at);
    let (served, withheld) = by_time.split_at(19);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![
            Hostile::AdvertisePopular,
            Hostile::Withhold {
                ids: withheld.iter().map(|e| e.id).collect(),
            },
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
    let [p, w, v] = [relays[0].0, relays[1].0, relays[2].0];
    let x = elsewhere(&db).await;
    let held: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, x)).collect();
    sightings_by_writer(&db, &held).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    let tapped = Arc::clone(&role.tapped);
    role.until(
        "the NEG sessions of 2023-11 of the three closed",
        || async {
            !asked_november(&db, p, "neg").await.is_empty()
                && !asked_november(&db, w, "neg").await.is_empty()
                && !asked_november(&db, v, "neg").await.is_empty()
        },
    )
    .await;
    let corpus = ids(&events.iter().collect::<Vec<_>>());
    let kept = ids(&served.iter().collect::<Vec<_>>());
    role.until("the neg sighting of each id that W serves", || async {
        sightings_by(&db, w, "neg").await == kept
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
    assert!(asked[0].len() == 20 && asked[0].is_subset(&corpus));
    assert!(asked[..3].iter().all(|r| *r == asked[0]), "{asked:?}");

    let (status, _, _, _, missing, _) = asked_november(&db, w, "neg").await.remove(0);
    assert_eq!((status.as_str(), missing), ("ok", 6));
    for e in withheld {
        assert!(!sightings_by(&db, w, "req").await.contains(&e.id));
    }

    let (status, t_from, t_to, _, missing, _) = asked_november(&db, v, "neg").await.remove(0);
    assert_eq!((status.as_str(), missing), ("interrupted", 20));
    assert!(sightings_by(&db, v, "neg").await.is_empty());
    assert_eq!(t_from, t_to, "covers nothing");
    assert_eq!(made_up.len(), 20);
    for id in &made_up {
        assert!(sightings_of(&db, id).await.is_empty());
    }
}

// spot::have_sample_served_is_inconsistent. Property: a NIP-77 relay that serves by id an id it left out of its set
// ends `inconsistent`: its session covers nothing, its held `neg` sightings are dropped, and the `req` sightings of the
// bodies it served by id stay, those of its piece and those of the sample. H (`Hostile::HideFromSet`) holds 40 events of
// 2023-11 and leaves those with an even first byte out of its NIP-77 set and of its broad answers, so the question after the
// set finds nothing; the record holds 12 of those as `live`
// sightings of H (H's local set: its have list, all of it sampled), half of the others from another relay (need ids
// whose body is known), and none of the rest. Hostile: H hides events from its set and serves them by id. Oracles: the
// request log of H, `sightings` and `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#spot-checks ("What
// a failed check does").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn have_sample_served_is_inconsistent() {
    let db = TempDb::new().await;
    let events = synthetic(40);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }],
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
    let (status, t_from, t_to, ..) = asked_november(&db, h, "neg").await.remove(0);
    assert_eq!(status, "inconsistent");
    assert_eq!(t_from, t_to, "covers nothing");
    let (have, known, unknown) = (ids(&have), ids(known), ids(unknown));
    let served: BTreeSet<EventId> = have.union(&unknown).copied().collect();
    role.until("a req sighting of each id that H served", || async {
        sightings_by(&db, h, "req").await.is_superset(&served)
    })
    .await;
    role.stop().await;

    assert!(
        sightings_by(&db, h, "neg").await.is_empty(),
        "no neg sighting"
    );
    let asked = asked_ids(&net, 0);
    assert!(asked.is_superset(&have), "the have sample: all of them");
    assert!(asked.is_subset(&served.union(&known).copied().collect()));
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
    // The probe can ask an id that W gave by id too: that is one of the missing ids.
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
    let caught = |rows: &[(String, u64, u64, u64, u64, i64)]| {
        rows.iter()
            .position(|(status, ..)| status == "inconsistent")
    };
    role.until("a later walk of 2023-11 caught W", || async {
        caught(&asked_november(&db, w, "req").await).is_some()
    })
    .await;
    role.stop().await;

    let rows = asked_november(&db, w, "req").await;
    // The window can be asked again before the grant is back: that walk proves nothing either.
    let unread = &rows[..caught(&rows).unwrap()];
    assert!(!unread.is_empty(), "{rows:?}");
    for (status, t_from, t_to, ..) in unread {
        assert_eq!(status, "interrupted");
        assert_eq!(t_from, t_to, "covers nothing");
    }
}

/// Whether a session waits for a lock on `refetch` that the session of `db` holds.
async fn step_waits(db: &TempDb) -> bool {
    let n: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE relation = 'refetch'::regclass AND NOT granted",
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
// `LOCK TABLE refetch`, so the plan step stops in the read of that table, as it stops in the load of a large window, and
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
    lock.batch_execute("BEGIN; LOCK TABLE refetch IN ACCESS EXCLUSIVE MODE")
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
// refetch`, as in `walk_check_answered_during_a_plan_step`; the test gives the checks to the stage, so the walks end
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
    lock.batch_execute("BEGIN; LOCK TABLE refetch IN ACCESS EXCLUSIVE MODE")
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
    let (_, committed) = tokio::join!(role.stop(), lock.batch_execute("COMMIT"));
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

// spot::missing_known_counts_all. Property: the final row of a walk counts every missing known id of its stretch, of
// which the check asks 20. W (class paged) holds 10 events of 2023-11; the record holds those, 57 other events of the
// month and one of each restricted kind as `live` sightings of W, which has none of the 61: it misses 57, as no absence
// of a restricted kind counts. A second paged relay P has all that the record holds of it, and its row says 0. Oracles:
// `samples` and `sessions FINAL`, read with SQL of these tests; docs/spec/collect.md#spot-checks ("`missing_known`").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_known_counts_all() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let gone = synthetic_at(57, SYNTHETIC_BASE + 86_400);
    let restricted = of_kinds(&[4, 78, 1059, 30078], SYNTHETIC_BASE - 3_600);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [w, p] = [relays[0].0, relays[1].0];
    let held: Vec<(&Event, RelayId)> = (events.iter().chain(&gone).chain(&restricted))
        .map(|e| (e, w))
        .chain(events.iter().map(|e| (e, p)))
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    for relay in [w, p] {
        role.until("the walk of 2023-11 closed", || async {
            !asked_november(&db, relay, "req").await.is_empty()
        })
        .await;
    }
    role.stop().await;

    let gone = ids(&gone.iter().collect::<Vec<_>>());
    for (relay, missing, asked) in [(w, 57, 20), (p, 0, 0)] {
        let (session, status, missing_known): (u64, String, u64) = db
            .clickhouse()
            .query(
                "SELECT id, toString(status), missing_known FROM sessions FINAL WHERE relay = ? AND method = 'req' \
                 AND t_from = ? AND t_to = ?",
            )
            .bind(relay.0)
            .bind(NOV_1)
            .bind(DEC_1)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!((status.as_str(), missing_known), ("ok", missing));
        let known: Vec<EventId> = (samples_of(&db, relay).await.iter())
            .filter(|s| s.session == session && s.claim == "known")
            .map(|s| s.id)
            .collect();
        assert_eq!(known.len(), asked);
        assert!(known.iter().all(|id| gone.contains(id)));
    }
}

// spot::restricted_never_sampled. Property: no id of a kind of the restricted set (4, 78, 1059,
// 30078) is put into a sample, a relay that keeps them from an anonymous reader still ends its sessions `ok`, and no
// absence is claimed for them. Two `Hostile::AuthorOnly` relays, one NIP-77 and one paged, hold 6 events of 2023-11 and
// 8 of the restricted kinds, which they serve only to a party after AUTH. The record holds 4 of the 8 and 3 events that
// neither relay has as `live` sightings of each relay and of X, a relay with no actor, and the other 4 from X only,
// with one event of kind 1 that neither relay has. So the have list of the NIP-77 session and the missing known ids of
// the walk hold the 4 and the 3: each sample asks the 3 only. The other 4 and the event of kind 1 are held elsewhere:
// that sample asks the event alone, and `bb.presence` answers none of the 4 `absent` on either relay, while it answers
// the event `absent` (the control: both windows are covered). Restricted: the sessions are anonymous, and the relays
// keep the 8 from them; with a key the relays (`Hostile::AuthReadOwn`) refuse each anonymous request, so the sessions
// that cover the windows have `access = auth`, and the relays keep the 8 from that key too, which is no party of them.
// Oracles: the request log of each replay relay, `sessions FINAL` and `bb.presence`, read with SQL of this test; the
// kinds of docs/spec/collect.md#restricted written out here, not the constant of `core`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restricted_never_sampled() {
    Box::pin(never_sampled(Hostile::AuthorOnly, None)).await;
    let signer = Signer::from_secret([200; 32]).unwrap();
    let (_offset, offset) = watch::channel(Some(0));
    let key = Identity::new(Arc::new(signer), offset);
    Box::pin(never_sampled(Hostile::AuthReadOwn, Some(key))).await;
}

async fn never_sampled(mode: Hostile, auth: Option<Identity>) {
    let access = if auth.is_some() { "auth" } else { "anon" };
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
        hostile: vec![mode.clone(), mode],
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
    let wiring = Wiring {
        auth,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let covered = "SELECT uniqExact(relay) FROM sessions FINAL WHERE status = 'ok' AND access = ? \
         AND method IN ('neg', 'req') AND t_from <= ? AND t_to >= ?";
    role.until("both sessions of 2023-11 closed", || async {
        let ch = db.clickhouse().query(covered);
        let ch = ch.bind(access).bind(NOV_1).bind(DEC_1);
        ch.fetch_one::<u64>().await.unwrap() == 2
    })
    .await;
    role.stop().await;

    let restricted: BTreeSet<EventId> = own.iter().chain(&elsewhere_only).map(|e| e.id).collect();
    let gone = ids(&gone.iter().collect::<Vec<_>>());
    // Only a walk answers a challenge: with the key the class of both is `paged`.
    let of_n = if access == "auth" { "req" } else { "neg" };
    for (i, relay, method) in [(0, n, of_n), (1, p, "req")] {
        let asked = asked_november(&db, relay, method).await;
        let ends: Vec<_> = asked.iter().map(|a| (a.0.as_str(), a.1, a.2)).collect();
        let covered = ("ok", NOV_1, DEC_1);
        match access {
            "anon" => assert_eq!(ends[0], covered, "{method}"),
            // The refused one covers nothing, and the same window is asked again with the key.
            _ => assert_eq!(
                ends[..2],
                [("refused_auth", DEC_1, DEC_1), covered],
                "{method}"
            ),
        }
        let asked = asked_ids(&net, i);
        assert!(
            asked.is_disjoint(&restricted),
            "{method}: a restricted id asked"
        );
        assert!(asked.is_superset(&gone), "{method}: the 3 others asked");
        assert!(asked.contains(&control.id), "{method}: the control asked");
        for e in &elsewhere_only {
            let answer = super::neg::presence(&db, &relays[i].1, &e.id).await;
            assert_ne!(answer, "absent", "{method}: kind {}", e.kind.0);
        }
        let answer = super::neg::presence(&db, &relays[i].1, &control.id).await;
        assert_eq!(answer, "absent", "{method}: the control");
    }
}

// spot::samples_rows_match_outcomes. Property: each id that a check asked gives one `samples` row of its session with the
// claim and the outcome of the table of the spec. Each of 4 months has three events: K, which the record holds as a
// sighting of N (NIP-77) and of W (paged), and E and D, which it holds from X only; N announces D. The months between
// them are covered, so each of the 4 is asked alone. The front of a relay changes its answers by id: in 2023-12 it lets
// them pass, and N holds D alone, W nothing; in 2023-06 both serve K and E, which they leave out of their set and broad
// answers, and D is asked under another id, so it never comes; in the two between, the first request gets `auth-required:` or a closed socket from N, `restricted:` or `error:` from W. Hostile:
// a relay that serves what it denied and does not serve what it announced. Race: the socket closes in the check.
// Oracles: `samples` and `sessions FINAL`, read with SQL of these tests; the table of docs/spec/collect.md#spot-checks
// ("What each check writes") by hand. The silent relay is in `bigbrotr-net::walk check_says_what_came_of_each_id`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn samples_rows_match_outcomes() {
    let db = TempDb::new().await;
    let [oct, sep, aug, jul, jun] = HISTORY;
    let months = [DEC_1, oct, aug, jun].map(|month| {
        let at = month + 86_400;
        [hidden_at(at), hidden_at(at + 3_600), shown_at(at + 7_200)]
    });
    let served = &months[3][..2];
    let announced = months.iter().map(|[.., d]| d);
    let x = elsewhere(&db).await;
    let (mut nets, mut relays) = (Vec::new(), Vec::new());
    for (class, replay, corpus, refusals) in [
        (
            Class::Nip77,
            ReplayClass::Nip77(Nip77::default()),
            announced.chain(served).cloned().collect(),
            ["auth-required: members only", "close"],
        ),
        (
            Class::Paged,
            ReplayClass::Paged,
            served.to_vec(),
            ["restricted: members only", "error: later"],
        ),
    ] {
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus,
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::HideFromSet { broad_req: true }],
            classes: vec![replay],
            served_log: None,
        })
        .await
        .unwrap();
        let hex = months
            .each_ref()
            .map(|m| m.each_ref().map(|e| hex::encode(e.id.0)));
        let refused = Arc::new(Mutex::new(BTreeSet::new()));
        let port = front(net.addr(0), move |text| {
            let of = |ids: &[String; 3]| by_id(text) && ids.iter().any(|id| text.contains(id));
            match hex.iter().position(of) {
                Some(month @ (1 | 2)) if refused.lock().unwrap().insert(month) => {
                    match refusals[month - 1] {
                        "close" => Up::Close,
                        why => closed(text, why),
                    }
                }
                Some(3) => Up::Pass(text.replace(&hex[3][2], &"0".repeat(64))),
                _ => Up::Pass(text.to_owned()),
            }
        })
        .await;
        relays.push(fronted(&db, port, class).await);
        nets.push(net);
    }
    let [n, w] = [relays[0].0, relays[1].0];
    let held: Vec<(&Event, RelayId)> = months
        .iter()
        .flat_map(|[k, e, d]| [(k, n), (k, w), (e, x), (d, x)])
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    for (epoch, relay) in [(2, n), (3, w)] {
        // The first row is the newest: history starts at its top.
        let covered = [
            (START_S - 86_400, super::asks::JAN_1),
            (NOV_1, DEC_1),
            (sep, oct),
            (jul, aug),
        ];
        super::asks::covered_at(&db, epoch, relay, &covered, super::asks::JAN_1).await;
    }
    let mut role = Role::start(&db, &relays, jun).await;
    role.until("a row of each id", || async {
        let mut all = true;
        for relay in [n, w] {
            let rows = samples_of(&db, relay).await;
            all &= (months.iter().flatten()).all(|e| rows.iter().any(|s| s.id == e.id));
        }
        all
    })
    .await;
    role.stop().await;
    for (relay, claim) in [(n, "announced"), (w, "elsewhere")] {
        let rows = samples_of(&db, relay).await;
        one_each(&db, &rows).await;
        for (month, [k, e, d]) in months.iter().enumerate() {
            let [absent, of_d] = match month {
                0 if relay == n => ["not_served", "served"],
                0 => ["not_served"; 2],
                3 => ["served", "not_served"],
                _ => ["not_checkable"; 2],
            };
            let want = BTreeSet::from([
                (k.id, "known", absent),
                (e.id, "elsewhere", absent),
                (d.id, claim, of_d),
            ]);
            // A window whose check failed is asked again, and then a served E is a known id.
            let first = rows.iter().find(|s| s.id == k.id).unwrap().session;
            let got: BTreeSet<_> = (rows.iter().filter(|s| s.session == first))
                .map(|s| (s.id, s.claim.as_str(), s.outcome.as_str()))
                .collect();
            assert_eq!(got, want, "relay {}, month {month}", relay.0);
        }
    }
}

/// 2020-01-01 00:00: the top of the window before 2020, one partition of 18,262 days (`plan::months`).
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
// window, in `created_at` then id order; what the relay lost there is one read of each of its two tables (#2655). The record holds as `live` sightings of R: 3 events of 1970, 3 of 2000, 3 of the last 3 s of 2019 and 1 of the first second of 2020, which is outside the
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

    let window = Window {
        t_from: 0,
        t_to: Y2020,
    };
    let set = relay_set(db.store(), window, (r, Access::Anon), |_| true)
        .await
        .unwrap();

    let mut expected: Vec<(u64, EventId)> = own.iter().map(|e| (e.created_at, e.id)).collect();
    expected.sort_unstable();
    assert_eq!(set, expected);
    let reads: Vec<String> = db
        .query_log(
            &format!(
                "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
                 AND query_kind = 'Select' AND has(tables, '{}.sightings') \
                 AND startsWith(query, 'SELECT created_at, id FROM sightings')",
                db.name()
            ),
            32,
        )
        .await;
    assert_eq!(reads.len(), 32, "one read for each span, not for each day");
    for table in ["retention", "transitions"] {
        let sql = format!(
            "SELECT query FROM system.query_log WHERE current_database = ? AND type = 'QueryFinish' \
             AND query_kind = 'Select' AND has(tables, '{}.{table}')",
            db.name()
        );
        let reads: Vec<String> = db.query_log(&sql, 1).await;
        assert_eq!(
            reads.len(),
            1,
            "{table}: one read for the window, not for each span"
        );
    }
}

// spot::absent_elsewhere_served_is_inconsistent. Property: a relay that leaves an id out of its answers and serves it
// by id ends `inconsistent` and covers nothing, also when this installation knows the id from another relay only. N
// (NIP-77) and P (paged) hold 60 events of 2023-11 and leave those with an even first byte out of their set and their
// broad answers; the record holds those from X alone and the others from X and Y, so by copies the ids that N announces
// and P returns come first and none of them says anything. Hostile: both relays hide events and serve them by id.
// Oracles: the request log of each relay, `sightings` and `sessions FINAL`, read with SQL of this test;
// docs/spec/collect.md#spot-checks (the row "absence of ids held elsewhere": at most 20 ids).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn absent_elsewhere_served_is_inconsistent() {
    let db = TempDb::new().await;
    let events = synthetic(60);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![
            Hostile::HideFromSet { broad_req: false },
            Hostile::HideFromSet { broad_req: true },
        ],
        classes: vec![ReplayClass::Nip77(Nip77::default()), ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [n, p] = [relays[0].0, relays[1].0];
    let x = elsewhere(&db).await;
    let y = registered(&db, "wss://y.example").await;
    let (left_out, shown): (Vec<&Event>, Vec<&Event>) = events.iter().partition(|e| hidden(e));
    assert!(left_out.len() > 20 && shown.len() > 20);
    let held: Vec<(&Event, RelayId)> = shown
        .iter()
        .flat_map(|e| [(*e, x), (*e, y)])
        .chain(left_out.iter().map(|e| (*e, x)))
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let left_out = ids(&left_out);
    let mut role = Role::start(&db, &relays, NOV_1).await;
    for (relay, method) in [(n, "neg"), (p, "req")] {
        role.until(
            &format!("{method}: closed, and 20 served ids sighted"),
            || async {
                let sighted = sightings_by(&db, relay, "req").await;
                !asked_november(&db, relay, method).await.is_empty()
                    && sighted.intersection(&left_out).count() >= 20
            },
        )
        .await;
        let (status, t_from, t_to, ..) = asked_november(&db, relay, method).await.remove(0);
        assert_eq!(
            (status.as_str(), t_from),
            ("inconsistent", t_to),
            "{method}: covers nothing"
        );
    }
    assert!(role.spots(SpotKind::Elsewhere, SpotResult::Failed) >= 2);
    assert_eq!(role.spots(SpotKind::Elsewhere, SpotResult::Passed), 0);
    role.stop().await;
    let of_walk = asked_by_id(&net, 1);
    assert_eq!(of_walk[0].len(), 20, "the check of the walk");
    assert!(of_walk[0].is_subset(&left_out), "{of_walk:?}");
}

// spot::auth_refusal_not_checkable. Property: a relay that answers each request by id with `CLOSED auth-required:`
// proves nothing by it: its sessions end `ok` and no claim of them counts as passed or failed. N and M (NIP-77) and P
// (paged) hold 20 events of 2023-11 and leave those with an even first byte out of their set and broad answers; the
// record holds those as `live` sightings of all three, the others from X, and 3 more events of the month from X only.
// M's local set holds the others too, so its session has no need sample that shows the refusal. Hostile: the relays
// hide events and refuse the request that would show it. Oracles: the request log of each relay, `sessions FINAL`, read
// with SQL of this test; docs/spec/collect.md#spot-checks ("Not checkable").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auth_refusal_not_checkable() {
    let db = TempDb::new().await;
    let events = synthetic(20);
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthIds { hide: true }; 3],
        classes: vec![nip77, ReplayClass::Paged, nip77],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [n, p, m] = [0, 1, 2].map(|i: usize| relays[i].0);
    let x = elsewhere(&db).await;
    let (left_out, shown): (Vec<&Event>, Vec<&Event>) = events.iter().partition(|e| hidden(e));
    let absent = synthetic_at(3, NOV_1 + 20 * 86_400);
    let held: Vec<(&Event, RelayId)> = left_out
        .iter()
        .flat_map(|e| [(*e, n), (*e, p), (*e, m)])
        .chain(shown.iter().flat_map(|e| [(*e, x), (*e, m)]))
        .chain(absent.iter().map(|e| (e, x)))
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &relays, NOV_1).await;
    role.until("the sessions of 2023-11 closed", || async {
        !asked_november(&db, n, "neg").await.is_empty()
            && !asked_november(&db, m, "neg").await.is_empty()
            && !asked_november(&db, p, "req").await.is_empty()
    })
    .await;
    for (i, relay, method) in [(0, n, "neg"), (1, p, "req"), (2, m, "neg")] {
        let (status, t_from, t_to, ..) = asked_november(&db, relay, method).await.remove(0);
        assert_eq!(
            (status.as_str(), t_from, t_to),
            ("ok", NOV_1, DEC_1),
            "{method}"
        );
        let asked = asked_ids(&net, i);
        assert!(
            asked.is_superset(&ids(&left_out)) && absent.iter().all(|e| asked.contains(&e.id)),
            "{method}: the check asked them"
        );
        let no_need = shown.iter().all(|e| !asked.contains(&e.id));
        assert_eq!(no_need, relay != n, "only N has a need sample");
    }
    for (kind, checks) in [
        (SpotKind::Need, 1),
        (SpotKind::Have, 2),
        (SpotKind::Walk, 1),
        (SpotKind::Elsewhere, 3),
    ] {
        assert_eq!(
            role.spots(kind, SpotResult::NotCheckable),
            checks,
            "{kind:?}"
        );
        assert_eq!(role.spots(kind, SpotResult::Passed), 0, "{kind:?}");
        assert_eq!(role.spots(kind, SpotResult::Failed), 0, "{kind:?}");
    }
    role.stop().await;
}

/// A kind 1 event at `at` whose id starts with an even byte (`hidden`), and one whose id does not.
pub(super) fn hidden_at(at: u64) -> Event {
    of_sort(at, true)
}

pub(super) fn shown_at(at: u64) -> Event {
    of_sort(at, false)
}

fn of_sort(at: u64, hides: bool) -> Event {
    of_author(0, 1, at, hides)
}

fn of_author(author: usize, kind: u16, at: u64, hides: bool) -> Event {
    let key = &fixtures::keys()[author];
    (0..)
        .map(|n| fixtures::signed(key, at, Kind(kind), Vec::new(), format!("hidden {n}")))
        .find(|e| hidden(e) == hides)
        .unwrap()
}

/// 2023-08-01 and 2023-09-01 at 00:00.
const AUG_1: u64 = 1_690_848_000;
const SEP_1: u64 = 1_693_526_400;

/// The wiring of a relay that fails every session: each step passes the first violation wait.
fn past_waits() -> Wiring {
    Wiring {
        step_s: 900,
        ..Wiring::default()
    }
}

/// The class and the depth limit of `relay` in its row.
async fn class_row(db: &TempDb, relay: RelayId) -> (Option<String>, Option<i64>) {
    let row = db
        .postgres()
        .query_one(
            "SELECT class, depth_limit FROM relay_status WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

// spot::three_in_a_row_move_down. Property: 3 sessions in a row that fail their checks move a relay from `nip77` to
// `paged` and 3 more from `paged` to `live`, where history asks it nothing; the tick writes the class into its row.
// H hides from its set and its broad answers an event of each month from 2023-08 on, one of each 12 h around the
// plan's clock among them, which the record holds as its `live` sightings and which it serves by id: every session
// ends `inconsistent`. The first walk asks the recent window again, which failed as `neg` sessions: no wait of a window
// holds for another method. Hostile: H, a relay that lies about ids in both methods. Oracles: `sessions FINAL` and
// `relay_status`, read with SQL of this test; docs/spec/collect.md#spot-checks ("3 in a row"), #history-wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_in_a_row_move_down() {
    let db = TempDb::new().await;
    let events: Vec<Event> = [AUG_1, SEP_1, OCT_1, NOV_1]
        .map(|month| month + 10 * 86_400)
        .into_iter()
        .chain((0..24).map(|n| START_S - 2 * 86_400 + n * 43_200))
        .map(hidden_at)
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let h = relays[0].0;
    write_class(&db, h, Class::Nip77).await;
    let own: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, h)).collect();
    sightings_by_writer_as(&db, &own, Method::Live).await;
    let mut role = Role::start_with(&db, &relays, AUG_1, past_waits()).await;
    let board = role.board.clone();
    let judged = |class| board.judged_of(h).is_some_and(|a| a.class == class);
    role.until("H is paged", || async { judged(Class::Paged) })
        .await;
    role.tick_rows(&db).await;
    assert_eq!(class_row(&db, h).await, (Some("paged".into()), None));
    assert_eq!(board.judged_of(h), None, "written");
    role.until("H is live", || async { judged(Class::Live) })
        .await;
    role.tick_rows(&db).await;
    assert_eq!(class_row(&db, h).await, (Some("live".into()), None));

    let failed = || async {
        let rows: Vec<(String, String, u64)> = db
            .clickhouse()
            .query(
                "SELECT toString(method), toString(status), JSONExtractUInt(filter, 'since') FROM sessions FINAL \
                 WHERE relay = ? AND method IN ('req', 'neg') ORDER BY id",
            )
            .bind(h.0)
            .fetch_all()
            .await
            .unwrap();
        rows
    };
    // A session that ran at the judgement ends; then none comes.
    steps_on(&mut role, 5).await;
    let rows = failed().await;
    let of = |method: &str| {
        let bad = |r: &&(String, String, u64)| r.0 == method && r.1 == "inconsistent";
        rows.iter().filter(bad).count()
    };
    assert!(of("neg") >= 3 && of("req") >= 3, "{rows:?}");
    let first_walk = rows.iter().position(|(m, ..)| m == "req").unwrap();
    assert!(first_walk >= 3, "a walk before the third failure: {rows:?}");
    assert_eq!(rows[first_walk].2, rows[1].2, "{rows:?}");
    steps_on(&mut role, 20).await;
    assert_eq!(
        failed().await.len(),
        rows.len(),
        "history asks nothing more"
    );
    role.stop().await;
}

// Property: an `ok` revisit between two failed months does not start the count of the failures again: a NIP-77 relay that
// hides an event of each month from 2023-08 to 2023-11, and nothing of its last 48 h, keeps its class after two failed
// months and is `paged` after the third. The test moves the clock of the plan and starts each session once the one
// before it has ended: 30 min after a revisit history has its turn, and 1 h after a month a revisit is due and the wait
// of a failed month is over. Hostile: the relay lies about ids of the old months only. Oracles: `sessions FINAL`, read
// with SQL of this test; docs/spec/collect.md#spot-checks ("3 sessions in a row"), #recent-walk and #history-wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_months_beside_ok_revisits() {
    let db = TempDb::new().await;
    let events = [AUG_1, SEP_1, OCT_1, NOV_1].map(|month| hidden_at(month + 10 * 86_400));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.to_vec(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let h = relays[0].0;
    write_class(&db, h, Class::Nip77).await;
    let own: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, h)).collect();
    sightings_by_writer_as(&db, &own, Method::Live).await;
    let wiring = Wiring {
        step_s: 1_800,
        every: Duration::from_secs(86_400),
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, AUG_1, wiring).await;
    let board = role.board.clone();
    let class = || board.judged_of(h).map(|a| a.class);
    // The sessions that ended, oldest first: whether it is a revisit, and its status.
    let ended = || async {
        let rows: Vec<(bool, String)> = db
            .clickhouse()
            .query(
                "SELECT JSONExtractBool(filter, 'revisit'), toString(status) FROM sessions FINAL \
                 WHERE relay = ? AND method = 'neg' AND status != 'open' ORDER BY id",
            )
            .bind(h.0)
            .fetch_all()
            .await
            .unwrap();
        rows
    };
    // The first step asks the newest window, which holds nothing that the relay hides.
    let mut sessions = vec![(false, "ok")];
    role.until("the newest window", || async { !ended().await.is_empty() })
        .await;
    let (month, revisit) = ((false, "inconsistent"), (true, "ok"));
    // The first failure is that of a range of two months: it counts for no class. The first revisit is due 1 h after the
    // session of the first step.
    let first = [(month, 0), (revisit, 0), (month, 0)];
    let then = [(revisit, 1), (month, 0), (revisit, 1), (month, 0)];
    for (next, skipped) in first.into_iter().chain(then) {
        role.skip(skipped);
        role.step().await;
        sessions.push(next);
        role.until(format!("the end of session {}", sessions.len()), || async {
            ended().await.len() == sessions.len()
        })
        .await;
    }
    let rows = ended().await;
    let rows: Vec<(bool, &str)> = rows.iter().map(|(r, s)| (*r, s.as_str())).collect();
    assert_eq!(rows, sessions);
    assert_eq!(class(), None, "a failed range and two failed months");
    // The first of these steps reads the third failure, and it has ended once the second one begins.
    role.step().await;
    role.step().await;
    assert_eq!(class(), Some(Class::Paged), "three failed months");
    role.stop().await;
}

// spot::depth_limit_keeps_class. Property: a relay that answers a broad filter for its last 30 days only, and serves
// older events by id, keeps its class: its recent windows end `ok`, the first window below them that fails gives its
// depth limit, and history asks nothing below that again. D (`Hostile::DepthLimit`, paged) holds events of 2023-11-14
// and 2023-12-04 and one of each month from 2023-08 to 2023-10, which the record holds as its `live` sightings.
// Hostile: D answers a deep window with an empty `EOSE`. Oracles: `sessions FINAL`, `relay_status` and the request log
// of D; docs/spec/collect.md#spot-checks ("Depth limit"): the top of the highest inconsistent window, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn depth_limit_keeps_class() {
    let db = TempDb::new().await;
    let old: Vec<Event> = [AUG_1, SEP_1, OCT_1]
        .map(|month| hidden_at(month + 10 * 86_400))
        .to_vec();
    let recent = synthetic(5)
        .into_iter()
        .chain(synthetic_at(5, START_S - 86_400));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: recent.chain(old.iter().cloned()).collect(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::DepthLimit { days: 30 }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let d = relays[0].0;
    write_class(&db, d, Class::Paged).await;
    let own: Vec<(&Event, RelayId)> = old.iter().map(|e| (e, d)).collect();
    sightings_by_writer_as(&db, &own, Method::Live).await;
    let mut role = Role::start(&db, &relays, AUG_1).await;
    let board = role.board.clone();
    let want = After {
        class: Class::Paged,
        depth_limit: Some(NOV_1),
    };
    role.until("the depth limit of D", || async {
        board.judged_of(d) == Some(want)
    })
    .await;
    role.tick_rows(&db).await;
    let nov_1 = i64::try_from(NOV_1).unwrap();
    assert_eq!(class_row(&db, d).await, (Some("paged".into()), Some(nov_1)));
    // 2023-11 failed first with 2023-10 in one range, which gives no depth limit, and is then asked alone.
    let november = asked_november(&db, d, "req").await;
    let november: Vec<_> = november
        .iter()
        .map(|(s, from, to, ..)| (s.as_str(), *from, *to))
        .collect();
    assert_eq!(
        november,
        [("inconsistent", DEC_1, DEC_1), ("ok", NOV_1, DEC_1)]
    );
    steps_on(&mut role, 5).await;
    let deep = || {
        let reqs = net.counters(0).reqs;
        let filters = reqs.into_iter().flat_map(|q| q.filters);
        let below =
            |f: &bigbrotr_replay::Filter| f.ids.is_none() && f.until.is_some_and(|u| u < NOV_1);
        filters.filter(below).count()
    };
    let asked = deep();
    assert!(asked >= 1);
    steps_on(&mut role, 20).await;
    assert_eq!(deep(), asked, "nothing asked below the depth limit");
    role.stop().await;
}

// Property: a depth limit stays when another session fails, days after it: every failed session since the probe is
// judged by the `ok` sessions of the 7 days before its own end. H (paged) was probed 6 d 22 h ago; the record holds its
// first session, a `violation` at the start of the plan, which gives the top of its range, an
// `ok` `req` window that ended 3 h before that probe, a deeper `inconsistent` one of 5 min after it, and the depth
// limit that this one gave. H hides events that it serves by id, so its windows fail now: 3 of them move it to `live`,
// with the depth limit in place, and the deep one is not one of the 3. Hostile: H. Oracles: `sessions FINAL` with SQL
// of this test; docs/spec/collect.md#spot-checks ("Depth limit": in the last 7 days, and it counts in no run).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn depth_limit_outlives_a_later_failure() {
    let db = TempDb::new().await;
    // One in every window that a step of the plan can ask.
    let events: Vec<Event> = (0..200)
        .map(|n| hidden_at(START_S - 600 + n * 600))
        .chain([hidden_at(NOV_1 + 10 * 86_400)])
        .collect();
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
    let h = relays[0].0;
    let probed = SystemTime::now() - Duration::from_secs(7 * 86_400 - 7_200);
    let probe = bigbrotr_store::pg::Probe {
        history_filter: None,
        class: Some(Class::Paged),
        probed_at: Some(probed),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
        again_at: None,
    };
    db.store().write_probe(h, probed, &probe).await.unwrap();
    db.postgres()
        .execute(
            "UPDATE relay_status SET depth_limit = $2 WHERE relay = $1",
            &[&i32::try_from(h.0).unwrap(), &i64::try_from(NOV_1).unwrap()],
        )
        .await
        .unwrap();
    let own: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, h)).collect();
    sightings_by_writer_as(&db, &own, Method::Live).await;
    let probed_ms = i64::try_from(unix_s(probed) * 1_000).unwrap();
    let ends = [
        (
            Status::Violation,
            (START_S, START_S),
            probed_ms - 4 * 3_600_000,
        ),
        (
            Status::Ok,
            (NOV_1, NOV_1 + 3_600),
            probed_ms - 3 * 3_600_000,
        ),
        (Status::Inconsistent, (OCT_1, NOV_1), probed_ms + 300_000),
    ];
    let mut epoch = testkit::epoch(2);
    for (n, (status, (from, to), ended_ms)) in (0..).zip(ends) {
        let said = status != Status::Inconsistent;
        epoch.push_session(SessionRow {
            // Far from the ids that the writer gives the runner's sessions.
            id: SessionId(1 << 40 | n),
            relay: h,
            access: bigbrotr_core::Access::Anon,
            method: SessionMethod::Req,
            filter: format!(r#"{{"since":{from},"until":{}}}"#, to - 1),
            t_from: if said { from } else { 0 },
            t_to: if said { to } else { 0 },
            started_ms: ended_ms - 1_000,
            ended_ms,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 1,
            rejected: Vec::new(),
            unserved: Vec::new(),
            tls: false,
            status,
            compared: 0,
            missing_known: 0,
        });
    }
    let mut writer = db.writer().await;
    let now = clock::now_ms();
    testkit::seal(&mut epoch, now, now);
    writer.commit(&epoch).await.unwrap();
    drop(writer);

    let mut role = Role::start_with(&db, &relays, AUG_1, past_waits()).await;
    let board = role.board.clone();
    role.until("H is live", || async {
        board.judged_of(h).is_some_and(|a| a.class == Class::Live)
    })
    .await;
    let after = After {
        class: Class::Live,
        depth_limit: Some(NOV_1),
    };
    assert_eq!(board.judged_of(h), Some(after));
    role.stop().await;
    let failed: u64 = db
        .clickhouse()
        .query(
            "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'req' AND status = 'inconsistent' \
             AND toUnixTimestamp64Milli(ended) >= ?",
        )
        .bind(h.0)
        .bind(now)
        .fetch_one()
        .await
        .unwrap();
    assert!(failed >= 3, "{failed} failed since the deep one");
}

// spot::late_event_not_asked. Property: an event that reaches a relay after its walk asked for the window, and before
// the check of that walk, fails no check: an id is asked only when its `created_at` is at least 1 h before the start of
// the session. The plan's clock starts at the wall clock. P (paged) has 5 events of the last day; the tap holds its
// reports from the check of the stretch that holds now − 30 min on. Then Q, which collect reads too, pushes an event of
// now − 1 min, P gets it as well, and the check runs. The record also holds one event of now − 2 h from X that P does
// not have: that one is asked (the control). Race: the event reaches P between the last page and the check. Oracles:
// the request log of P and `sessions FINAL`, read with SQL of this test; docs/spec/collect.md#spot-checks ("Only
// settled ids").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_event_not_asked() {
    let db = TempDb::new().await;
    let now = unix_s(SystemTime::now());
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(5, now - 80_000),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 2],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [p, q] = [relays[0].0, relays[1].0];
    let x = elsewhere(&db).await;
    let (late, control) = (hidden_at(now - 60), hidden_at(now - 7_200));
    sightings_by_writer_as(&db, &[(&control, x)], Method::Live).await;
    let half_hour = now - 1_800;
    let wiring = Wiring {
        step_s: 1,
        first_step: now - START_S,
        hold_from: vec![(p, Trigger::Check(half_hour))],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, now - 86_400, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the check held", || async {
        let t = tapped.lock().unwrap();
        t.held_from
            .iter()
            .any(|(_, r)| matches!(r, Report::Checkpoint { .. }))
    })
    .await;
    role.until("Q live", || async {
        live_sessions(&db, q).await.len() == 1
    })
    .await;
    net.publish(1, late.clone());
    let of_q = BTreeSet::from([(q.0, "live".to_owned())]);
    role.until("the late event from Q in the record", || async {
        sightings_of(&db, &late.id).await == of_q
    })
    .await;
    net.publish(0, late.clone());
    role.release(p);
    role.until("the walk closed", || async {
        !asked_at(&db, p, "req", half_hour).await.is_empty()
    })
    .await;
    role.stop().await;
    let (status, t_from, t_to, ..) = asked_at(&db, p, "req", half_hour).await.remove(0);
    assert_eq!(status, "ok");
    assert!(t_from <= half_hour && half_hour < t_to);
    let asked = asked_ids(&net, 0);
    assert!(asked.contains(&control.id), "the control asked");
    assert!(!asked.contains(&late.id), "the late event asked");
}

/// A checker on the record of `db`.
async fn checker(db: &TempDb) -> Checker {
    let store = Arc::new(db.store_as("collect").await);
    let hub = Hub::new().0;
    Checker {
        targets: HashMap::new(),
        store: Arc::clone(&store),
        hub: hub.clone(),
        actors: Actors::default(),
        provenance: true,
        spread: std::hash::RandomState::new(),
        pools: Elsewhere::new((store, hub), 7),
    }
}

/// The check of a walk of 2023-11 on `relay` that returned `named` and could not read the second `full` whole.
fn november(relay: RelayId, named: HashMap<EventId, u64>, full: u64) -> admit::SpotCheck {
    admit::SpotCheck {
        session: SessionId(7),
        relay,
        access: Access::Anon,
        stretch: Stretch {
            window: Window {
                t_from: NOV_1,
                t_to: DEC_1,
            },
            started: unix_s(SystemTime::now()),
            saturated: vec![full],
            kinds: AskedKinds::default(),
            named: Named::walked(named),
        },
        of_neg: None,
    }
}

// spot::targets_wait_for_the_read_of_the_start. Property: with an engine that is slow at the start of collect a check
// neither waits for the read of the requests that came before it nor loses them: a session whose check comes first asks no
// target, and the next one, after the read, asks the target. A session after that has
// none left. A request that the relay gave again in this process, and first before the last session that asked, names
// nothing. Source of truth: docs/spec/collect.md#spot-checks ("Deleted targets"), by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn targets_wait_for_the_read_of_the_start() {
    let db = crate::record::database().await;
    let r = registered(&db, "wss://r.example").await;
    let (target, old) = (shown_at(NOV_1 + 86_400), shown_at(NOV_1 + 86_500));
    let request = deletion(0, NOV_1 + 90_000, &[&target]);
    let repeated = deletion(0, NOV_1 + 90_001, &[&old]);
    let copies = [
        (&target, r, 600),
        (&old, r, 600),
        (&repeated, r, 500),
        (&request, r, 120),
    ];
    given_ago(&db, &copies).await;
    let asked_ago = clock::now_ms() - 240 * 60_000;
    let last = GivenBefore {
        asked: HashMap::from([(r, asked_ago)]),
        requests: HashMap::new(),
    };
    let checker = checker(&db).await;
    let check = november(r, HashMap::new(), NOV_1);
    let due = checker.due(&check).await.unwrap();
    assert_eq!(
        (due.ids.len(), due.to_ms),
        (0, None),
        "nothing is known yet"
    );

    checker.hub.requests_before(last, 81, (0, clock::now_ms()));
    let given = |e: &Event, minutes: i64| Given {
        created_at: e.created_at,
        id: e.id,
        at_ms: clock::now_ms() - minutes * 60_000,
    };
    checker.hub.gave(r, given(&repeated, 90), false);
    let due = checker.due(&check).await.unwrap();
    assert!(due.ids.is_empty(), "a repeat names nothing");

    let parts = (Arc::clone(&checker.store), checker.hub.clone());
    let (tried, _answer) = oneshot::channel();
    requests_before(parts, check.stretch.started, tried).await;
    let due = checker.due(&check).await.unwrap();
    let ids: BTreeSet<EventId> = due.ids.iter().map(|k| k.id).collect();
    assert_eq!(ids, BTreeSet::from([target.id, old.id]), "both, once read");
    checker.hub.targeted(check.session, r, due.to_ms.unwrap());
    let due = checker.due(&check).await.unwrap();
    assert!(due.ids.is_empty());
    assert!(due.to_ms.is_some());
}

// spot::old_requests_leave_room_for_live_ones. Property: while history reads old months a check asks as many targets as
// without it: 20 requests that came live each name an event that the relay held, 1,000 old ones that a walk brought in
// the same hour name nothing, and the session asks all 20. Source of truth: the lists, by hand from
// docs/spec/collect.md#spot-checks ("Deleted targets").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_requests_leave_room_for_live_ones() {
    let db = crate::record::database().await;
    let r = registered(&db, "wss://r.example").await;
    let now = clock::now_ms();
    let hours_ago = |h: i64| u64::try_from(now / 1_000 - h * 3_600).unwrap();
    let targets: Vec<Event> = (0..20).map(|n| shown_at(NOV_1 + 60 * n)).collect();
    let requests: Vec<Event> = (0..)
        .zip(&targets)
        .map(|(n, t)| deletion(0, hours_ago(3) + n, &[t]))
        .collect();
    let given: Vec<_> = (targets.iter().map(|e| (e, r, 600)))
        .chain(requests.iter().map(|e| (e, r, 120)))
        .collect();
    given_ago(&db, &given).await;
    let checker = checker(&db).await;
    checker
        .hub
        .requests_before(GivenBefore::default(), 81, (0, 0));
    let at_ms = now - 120 * 60_000;
    for n in 0..1_000_u32 {
        let mut id = [9; 32];
        id[..4].copy_from_slice(&n.to_be_bytes());
        let (created_at, id) = (NOV_1 + u64::from(n), EventId(id));
        checker.hub.gave(
            r,
            Given {
                created_at,
                id,
                at_ms,
            },
            false,
        );
    }
    for e in &requests {
        let (created_at, id) = (e.created_at, e.id);
        checker.hub.gave(
            r,
            Given {
                created_at,
                id,
                at_ms,
            },
            false,
        );
    }
    let due = checker
        .due(&november(r, HashMap::new(), NOV_1))
        .await
        .unwrap();
    let got: BTreeSet<EventId> = due.ids.iter().map(|k| k.id).collect();
    assert_eq!(got, targets.iter().map(|t| t.id).collect());
}

// spot::pool_read_past_unclaimed_ids. Property: the ids that a session claims the absence of are found behind more than
// a sample of more replicated ids that it claims nothing of, in a month, from its pool, as in a stretch of two days,
// from the seconds of it, and in the last two days, from the pools of their hours: 45 ids of a full second, each held
// from two relays, and 5 of the days after it from one.
// Hostile: a relay that fills a second with popular ids to push the others out of the sample. Source of truth: the 5
// events, by hand; docs/spec/collect.md#spot-checks ("at most 20, the most replicated first", and a full second claims
// nothing).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_read_past_unclaimed_ids() {
    let db = TempDb::new().await;
    let key = &fixtures::keys()[0];
    let r = registered(&db, "wss://r.example").await;
    let x = elsewhere(&db).await;
    let y = registered(&db, "wss://y.example").await;
    let old = NOV_1 + 86_400;
    let recent = unix_s(SystemTime::now()) - 2 * 86_400 - 7_200;
    let month = Window {
        t_from: NOV_1,
        t_to: DEC_1,
    };
    let two_days = |from| Window {
        t_from: from,
        t_to: from + 2 * 86_400,
    };
    let cases = [
        (old, month, 5),
        (old, two_days(old), 1),
        (recent, two_days(recent), 1),
    ];
    let mut planted = BTreeMap::new();
    for (full, days) in [(old, 5), (recent, 1)] {
        let signed = |at, text| fixtures::signed(key, at, Kind(1), Vec::new(), text);
        let popular: Vec<Event> = (0..45)
            .map(|n| signed(full, format!("popular {n}")))
            .collect();
        let others: Vec<Event> = (1..=days)
            .map(|day| signed(full + day * 86_400, day.to_string()))
            .collect();
        let held: Vec<(&Event, RelayId)> = popular
            .iter()
            .flat_map(|e| [(e, x), (e, y)])
            .chain(others.iter().map(|e| (e, x)))
            .collect();
        sightings_by_writer_as(&db, &held, Method::Live).await;
        planted.insert(full, others);
    }
    for (full, window, want) in cases {
        let want = &planted[&full][..want];
        let mut check = november(r, HashMap::new(), full);
        check.stretch.window = window;
        let asks = checker(&db).await.ids(&check).await.unwrap();
        let (known, elsewhere) = (asks.known, asks.elsewhere);
        assert!(known.is_empty());
        assert_eq!(elsewhere.len(), want.len(), "{window:?}");
        let got: BTreeSet<EventId> = elsewhere.iter().map(|k| k.id).collect();
        assert_eq!(got, ids(&want.iter().collect::<Vec<_>>()), "{window:?}");
    }
}

// spot::a_month_with_nothing_is_not_asked. Property: a check asks the record what its relay gave only of a month of which
// the relay gave something before the session began. So an id that live gave in this run, before the session, is still one
// that the walk misses, and so is one of a month that the check itself reads first. Race: the id came in the second in
// which the session began. Source of truth: docs/spec/collect.md#given-months, one event in the record, and the times by
// hand.
#[tokio::test]
async fn a_month_with_nothing_is_not_asked() {
    let db = TempDb::new().await;
    let r = registered(&db, "wss://r.example").await;
    let events = of_kinds(&[1], NOV_1 + 9 * 86_400);
    let e = &events[0];
    sightings_by_writer_as(&db, &[(e, r)], Method::Live).await;
    let mut check = november(r, HashMap::new(), DEC_1);
    check.stretch.started += 60;
    let began = check.stretch.given_by();
    let nov = Partition::of(NOV_1);
    // What an earlier read found of the month, when an id of it came in this run, and whether the check asks the event.
    for (name, before, gave_at, asked) in [
        ("nobody read it", None, None, true),
        ("it was there", Some(vec![(r, nov)]), None, true),
        ("nothing", Some(Vec::new()), None, false),
        (
            "live gave it before the session",
            Some(Vec::new()),
            Some(began),
            true,
        ),
        (
            "and after it began",
            Some(Vec::new()),
            Some(began + 1),
            false,
        ),
    ] {
        let mut c = checker(&db).await;
        if let Some(rows) = before {
            c.hub.months().given().before(&[nov], rows);
        }
        if let Some(at_ms) = gave_at {
            c.hub.months().given().gave(r, e.created_at, at_ms);
        }
        let known = c.ids(&check).await.unwrap().known;
        assert_eq!(known.iter().any(|k| k.id == e.id), asked, "{name}");
    }
}

// spot::the_present_state_reads_no_pool. Property: a session of the present state asks no id that other relays gave, so it
// reads no pool of a month, and a session of every kind after it reads that pool as the first: it finds an event that came
// between the two, which a pool read before would not hold for an hour. Failing input: 45 popular notes in a month below
// `since`. Source of truth: docs/spec/collect.md#present-state, and the events by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_present_state_reads_no_pool() {
    let db = TempDb::new().await;
    let r = registered(&db, "wss://r.example").await;
    let x = elsewhere(&db).await;
    let y = registered(&db, "wss://y.example").await;
    let dense = of_kinds(&[1; 45], NOV_1 + 86_400);
    let held: Vec<(&Event, RelayId)> = dense.iter().flat_map(|e| [(e, x), (e, y)]).collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut c = checker(&db).await;
    let mut check = november(r, HashMap::new(), DEC_1);
    check.stretch.kinds.asked = Some(BELOW_SINCE.map(|k| k.0).to_vec());
    let asks = c.ids(&check).await.unwrap();
    assert!(asks.known.is_empty() && asks.elsewhere.is_empty());

    let new = of_kinds(&[1], NOV_1 + 9 * 86_400);
    let w = registered(&db, "wss://w.example").await;
    let by: Vec<(&Event, RelayId)> = [x, y, w].map(|relay| (&new[0], relay)).to_vec();
    sightings_by_writer_as(&db, &by, Method::Live).await;
    let found = c.ids(&november(r, HashMap::new(), DEC_1)).await.unwrap();
    assert!(found.elsewhere.iter().any(|k| k.id == new[0].id));
}

// spot::ids_of_each_month_from_its_pool. Property: a stretch of two months gets 20 ids held elsewhere of each month,
// the most replicated ones that the relay did not give, also when it gave most of those in the pool: the others come
// from the seconds of the month; the pool of a month is read once for every relay, and again an hour later while it is thin. X gave 60 events of one day of
// 2023-11, Y the first 25 of them too and R the first 25 and the next 10; X gave 30 events of 2023-10. Hostile: R gave
// the most replicated ones. Source of truth: docs/spec/collect.md#spot-checks ("Where the ids held elsewhere come
// from"); the events by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ids_of_each_month_from_its_pool() {
    let db = TempDb::new().await;
    let (nov, oct) = (
        of_kinds(&[1; 60], NOV_1 + 86_400),
        of_kinds(&[1; 30], OCT_1 + 86_400),
    );
    let r = registered(&db, "wss://r.example").await;
    let z = registered(&db, "wss://z.example").await;
    let x = elsewhere(&db).await;
    let y = registered(&db, "wss://y.example").await;
    let of_x = nov.iter().chain(&oct).map(|e| (e, x));
    let of_y = nov[..25].iter().map(|e| (e, y));
    let of_r = nov[..35].iter().map(|e| (e, r));
    let held: Vec<(&Event, RelayId)> = of_x.chain(of_y).chain(of_r).collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;

    let mut c = checker(&db).await;
    let now = clock::now_ms();
    let mut sample = async |relay, at: i64| {
        let mut check = november(relay, HashMap::new(), DEC_1);
        check.stretch.window.t_from = OCT_1;
        let window = check.stretch.window;
        let of = (&check.stretch, window);
        let got = c.pools.sample(relay, of, (3, at)).await.unwrap();
        let (of_oct, of_nov) = got
            .iter()
            .partition::<Vec<Known>, _>(|k| k.created_at < NOV_1);
        let ids = |of: Vec<Known>| of.into_iter().map(|k| k.id).collect::<BTreeSet<EventId>>();
        (ids(of_oct), ids(of_nov))
    };
    let all = |events: &[Event]| ids(&events.iter().collect::<Vec<_>>());
    // Of 2023-11 the pool has the 35 with two or three copies, and 15 of the others.
    let (of_oct, of_nov) = sample(r, now).await;
    assert!(of_oct.len() == 20 && of_oct.is_subset(&all(&oct)));
    assert!(of_nov.len() == 20 && of_nov.is_subset(&all(&nov[35..])));
    let (_, of_nov) = sample(z, now).await;
    assert!(of_nov.len() == 20 && of_nov.is_subset(&all(&nov[..25])));

    // One event of four relays, the most replicated one, given since.
    let new = of_kinds(&[1], NOV_1 + 9 * 86_400);
    let w = registered(&db, "wss://w.example").await;
    let by: Vec<(&Event, RelayId)> = [r, x, y, w].map(|relay| (&new[0], relay)).to_vec();
    sightings_by_writer_as(&db, &by, Method::Live).await;
    for (after_ms, there) in [(3_599_999, false), (3_600_000, true)] {
        let (_, of_nov) = sample(z, now + after_ms).await;
        assert_eq!(of_nov.contains(&new[0].id), there, "{after_ms} ms later");
    }
}

// spot::ids_of_the_last_days_from_pools_of_hours. Property: a stretch of the last three days, longer than an hour, gets
// 20 ids held elsewhere in all, also over the border of a month: the most replicated ones that the relay did not give,
// from the seconds of the stretch when it gave every id of the pools. The pool of an hour is read once for every relay
// and again a day later, or an hour later while it is thin; an hour that comes into the window is read at once. A shorter
// stretch, and an older one of two days or less, reads its own ids each time. X gave 130 events of one hour, Y and R the
// first 100 of them too. Hostile: R gave the most replicated ones. Source of truth: docs/spec/collect.md#held-elsewhere;
// the events by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ids_of_the_last_days_from_pools_of_hours() {
    const HOUR: u64 = 3_600;
    let db = TempDb::new().await;
    let r = registered(&db, "wss://r.example").await;
    let z = registered(&db, "wss://z.example").await;
    let x = elsewhere(&db).await;
    let y = registered(&db, "wss://y.example").await;
    // A window over the border of 2023-12, asked an hour after its end.
    let top = DEC_1 + 12 * HOUR;
    let day = |later: u64| Window {
        t_from: top + later * HOUR - 24 * HOUR,
        t_to: top + later * HOUR,
    };
    let now = |later: u64| i64::try_from((top + (1 + later) * HOUR) * 1_000).unwrap();
    let full = of_kinds(&[1; 130], top - 9 * HOUR);
    let held: Vec<(&Event, RelayId)> = (full.iter().map(|e| (e, x)))
        .chain(full[..100].iter().flat_map(|e| [(e, y), (e, r)]))
        .collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;

    let mut c = checker(&db).await;
    let mut sample = async |relay, window: Window, now_ms: i64| {
        let mut check = november(relay, HashMap::new(), 0);
        check.stretch.window = window;
        let of = (&check.stretch, window);
        let got = c.pools.sample(relay, of, (3, now_ms)).await;
        let ids: Vec<EventId> = got.unwrap().into_iter().map(|k| k.id).collect();
        ids.into_iter().collect::<BTreeSet<EventId>>()
    };
    let all = |events: &[Event]| ids(&events.iter().collect::<Vec<_>>());
    let got = sample(r, day(0), now(0)).await;
    assert!(got.len() == 20 && got.is_subset(&all(&full[100..])));
    let got = sample(z, day(0), now(0)).await;
    assert!(got.len() == 20 && got.is_subset(&all(&full[..100])));

    // Three events of four relays, the most replicated ones, given since: of the full hour, of an empty one, and of the
    // hour that comes next into the window.
    let new = [top - 9 * HOUR + 1_800, top - 2 * HOUR, top].map(|at| of_kinds(&[1], at).remove(0));
    let w = registered(&db, "wss://w.example").await;
    let by: Vec<(&Event, RelayId)> = new
        .iter()
        .flat_map(|e| [r, x, y, w].map(|relay| (e, relay)))
        .collect();
    sightings_by_writer_as(&db, &by, Method::Live).await;
    let of = |t_from, t_to| Window { t_from, t_to };
    let hour = top - 9 * HOUR;
    let bottom = top + HOUR - 72 * HOUR;
    for (window, there) in [
        // Its own seconds; the pool of the hour, read before; the same, at the start of the last days; the pool of the
        // month, read now.
        (of(hour, hour + HOUR), true),
        (of(hour, hour + HOUR + 1), false),
        (of(bottom, top), false),
        (of(bottom - 1, top), true),
    ] {
        let got = sample(z, window, now(0)).await;
        assert_eq!(got.len(), 20);
        assert_eq!(got.contains(&new[0].id), there, "{window:?}");
    }
    // One more, in the hours before the last days.
    let old = of_kinds(&[1], bottom - HOUR);
    let by: Vec<(&Event, RelayId)> = [r, x, y, w].map(|relay| (&old[0], relay)).to_vec();
    sightings_by_writer_as(&db, &by, Method::Live).await;
    let two_days = of(bottom - 2 * HOUR, bottom + 46 * HOUR);
    let more = of(bottom - 2 * HOUR, bottom + 46 * HOUR + 1);
    for (window, there) in [(two_days, &old[..]), (more, &[])] {
        let got = sample(z, window, now(0)).await;
        assert_eq!(got, all(there), "{window:?}");
    }
    for (window, now_ms, there) in [
        (day(0), now(0), [false, false, false]),
        (day(1), now(1) - 1, [false, false, true]),
        (day(1), now(1), [false, true, true]),
        (day(1), now(24) - 1, [false, true, true]),
        (day(1), now(24), [true, true, true]),
    ] {
        let got = sample(z, window, now_ms).await;
        assert_eq!(got.len(), 20);
        let has = new.each_ref().map(|e| got.contains(&e.id));
        assert_eq!(has, there, "{now_ms}");
    }
}

// spot::ids_given_after_the_pools_were_read. Property: a stretch of the last days gets the ids held elsewhere that came
// after the first check read its pools, with no wait for the next read of them. Restricted case: the first start, an empty
// record at the first check. X gave 30 events since. Source of truth: docs/spec/collect.md#held-elsewhere; the events by
// hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ids_given_after_the_pools_were_read() {
    let db = TempDb::new().await;
    let r = registered(&db, "wss://r.example").await;
    let x = elsewhere(&db).await;
    let top = unix_s(SystemTime::now()) - 3_600;
    let mut check = november(r, HashMap::new(), 0);
    check.stretch.window = Window {
        t_from: top - 2 * 86_400,
        t_to: top,
    };
    let mut c = checker(&db).await;
    assert!(c.ids(&check).await.unwrap().elsewhere.is_empty());
    let given = of_kinds(&[1; 30], top - 86_400);
    let held: Vec<(&Event, RelayId)> = given.iter().map(|e| (e, x)).collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let asked = c.ids(&check).await.unwrap().elsewhere;
    assert_eq!(asked.len(), 20);
    let given = ids(&given.iter().collect::<Vec<_>>());
    assert!(asked.iter().all(|k| given.contains(&k.id)));
}

/// The end that the runner writes for the walk of `november`, once `c` checked it.
fn end_of_november(c: &Checker, relay: RelayId) -> (Status, u64) {
    let mut e = SessionEnd {
        retry: None,
        session: SessionId(7),
        relay,
        access: Access::Anon,
        method: Method::Req,
        filter: "{}".into(),
        asked_from: 0,
        fit: Fit::Whole,
        window: Window {
            t_from: NOV_1,
            t_to: DEC_1,
        },
        started_ms: 0,
        ended_ms: 1,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 0,
        rejected: BTreeMap::new(),
        unserved: Vec::new(),
        status: Status::Ok,
        asked: true,
        gap_from_ms: None,
        cause: None,
        parked: false,
        unclaimed: None,
        cut: None,
        read: None,
    };
    c.hub.cut_unproved(&mut e);
    (e.status, e.window.t_from)
}

// spot::closed_window_kinds_of_the_record. Property: the check of a walk whose window closed, so the map holds none of its
// ids, counts and samples the missing known ids by their kinds in the record: 25 that the walk claims to have read, 20 of
// them asked, none of a restricted kind, none that it returned, none of its full second, none that the relay gave first
// after the walk started, though it was created before. With only restricted ids it asks
// nothing and counts none, and the stretch is proved. Hostile: a relay whose missing ids are all restricted. Source of
// truth: docs/spec/collect.md#spot-checks (the row "REQ walk", "at most 20, random; all if fewer", "`missing_known`"),
// #restricted (rule 1); the events, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_window_kinds_of_the_record() {
    let db = TempDb::new().await;
    let full = NOV_1 + 86_400;
    let notes = of_kinds(&[1; 26], NOV_1);
    let (returned, claimed) = notes.split_first().unwrap();
    let others = [of_kinds(&[4, 1059], NOV_1 + 3_600), of_kinds(&[1], full)].concat();
    let wraps = of_kinds(&[1059; 101], NOV_1 + 7_200);
    let r = registered(&db, "wss://r.example").await;
    let only_wraps = registered(&db, "wss://only-wraps.example").await;
    let late = of_kinds(&[1; 9], NOV_1 + 9_000);
    let started = unix_s(SystemTime::now());
    let start_ms = i64::try_from(started).unwrap() * 1_000;
    let of_r = notes.iter().chain(&others).map(|e| (e, r, start_ms));
    let of_wraps = wraps.iter().map(|e| (e, only_wraps, start_ms));
    let of_late = late.iter().map(|e| (e, r, start_ms + 1));
    let held: Vec<_> = of_r.chain(of_wraps).chain(of_late).collect();
    sightings_given(&db, &held, Method::Live).await;
    let checked = async |relay, named| {
        let mut c = checker(&db).await;
        c.hub.run(SessionId(7));
        let mut check = november(relay, named, full);
        check.stretch.started = started;
        let known = c.ids(&check).await.unwrap().known;
        let count = c.hub.take_missing(SessionId(7));
        (known, count, end_of_november(&c, relay))
    };

    let named = HashMap::from([(returned.id, returned.created_at)]);
    let (known, count, end) = checked(r, named).await;
    let sample: BTreeSet<EventId> = known.iter().map(|k| k.id).collect();
    assert_eq!((known.len(), sample.len(), count), (20, 20, 25));
    assert!(sample.is_subset(&ids(&claimed.iter().collect::<Vec<_>>())));
    assert_eq!(end, (Status::Ok, NOV_1));
    let wraps = checked(only_wraps, HashMap::new()).await;
    assert_eq!(wraps, (Vec::new(), 0, (Status::Ok, NOV_1)));
}

/// The checks of a relay that leaves out of each list the first of the two events of each kind of `kinds`, an older and
/// a newer version of one author, kind and `d`, in 2023-11 and, when it ends `ok`, in 2023-10, and serves it by id. The
/// record holds both as `live` sightings of it. The two months are one range.
async fn list_of_the_newest(class: ReplayClass, method: &str, kinds: &[u16], status: &str) {
    let db = TempDb::new().await;
    // The window after a false list waits.
    let months = &[NOV_1, OCT_1][..if status == "ok" { 2 } else { 1 }];
    let mut pairs = Vec::new();
    for (author, month) in months.iter().enumerate() {
        let at = month + 86_400;
        pairs.extend(kinds.iter().map(|&k| {
            let new = of_author(author, k, at + 60, false);
            (of_author(author, k, at, true), new)
        }));
    }
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: pairs
            .iter()
            .flat_map(|(o, n)| [o.clone(), n.clone()])
            .collect(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::HideFromSet { broad_req: true }],
        classes: vec![class],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let (r, url) = &relays[0];
    let held: Vec<(&Event, RelayId)> = pairs.iter().flat_map(|(o, n)| [(o, *r), (n, *r)]).collect();
    sightings_by_writer_as(&db, &held, Method::Live).await;
    let mut role = Role::start(&db, &relays, OCT_1).await;
    role.until("the range closed", || async {
        !asked_at(&db, *r, method, NOV_1).await.is_empty()
    })
    .await;
    role.stop().await;

    let asked = asked_ids(&net, 0);
    let (got, t_from, t_to, ..) = asked_at(&db, *r, method, NOV_1).await.remove(0);
    assert_eq!(got, status, "{method}");
    let covered = if status == "ok" {
        (OCT_1, DEC_1)
    } else {
        (DEC_1, DEC_1)
    };
    assert_eq!((t_from, t_to), covered, "{method}");
    for (old, _) in &pairs {
        assert_eq!(asked.contains(&old.id), status != "ok", "{method}");
    }
    if status == "ok" {
        // Replaced, and no removal by the relay.
        let (old, new) = &pairs[0];
        assert_eq!(super::neg::presence(&db, url, &old.id).await, "served");
        let reader = db.store_as(&db.reader().await).await;
        for (e, replaced) in [(old, true), (new, false)] {
            let id = Input::Hex(e.id);
            let found = lookup::event(&reader, &id, None, clock::now_ms()).await;
            assert_eq!(found.unwrap().doc.marks.replaced, replaced);
        }
    }
    let removed: u64 = db
        .clickhouse()
        .query("SELECT count() FROM transitions")
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(removed, 0);
}

// neg::replaced_version_is_no_violation and spot::walk_replaced_version_is_no_violation. Property: a relay that lists
// only the newest version of a replaceable or addressable event, and serves the replaced one by id, hides nothing: its
// sessions are `ok`, cover their windows one after the other, and ask no such id; the record says `replaced` of the old
// version, `served` of it on that relay, and holds no removal. A relay that does the same with a regular event ends
// `inconsistent`. Source of truth: NIP-01; docs/spec/collect.md#spot-checks ("Only kinds without versions"); the
// request log of the replay relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn walk_replaced_version_is_no_violation() {
    Box::pin(list_of_the_newest(
        ReplayClass::Paged,
        "req",
        &[0, 10_002, 30_315],
        "ok",
    ))
    .await;
    Box::pin(list_of_the_newest(
        ReplayClass::Paged,
        "req",
        &[1],
        "inconsistent",
    ))
    .await;
}

pub(super) async fn set_of_the_newest() {
    let nip77 = || ReplayClass::Nip77(Nip77::default());
    Box::pin(list_of_the_newest(
        nip77(),
        "neg",
        &[0, 10_002, 30_315],
        "ok",
    ))
    .await;
    Box::pin(list_of_the_newest(nip77(), "neg", &[1], "inconsistent")).await;
}

/// The request of `author`, one of the test keys, to delete the events `targets`, at `at`.
pub(super) fn deletion(author: usize, at: u64, targets: &[&Event]) -> Event {
    let tags = (targets.iter())
        .map(|e| vec!["e".to_owned(), hex::encode(e.id.0)])
        .collect();
    fixtures::signed(&fixtures::keys()[author], at, Kind(5), tags, String::new())
}

/// The record holds each copy as `relay` gave it `minutes` ago.
async fn given_ago(db: &TempDb, copies: &[(&Event, RelayId, i64)]) {
    let now = clock::now_ms();
    let copies: Vec<_> = (copies.iter())
        .map(|&(e, r, minutes)| (e, r, now - minutes * 60_000))
        .collect();
    sightings_given(db, &copies, Method::Req).await;
}

/// The `deleted_target` rows of `relay`: the ids with their outcomes.
pub(super) async fn targets_of(db: &TempDb, relay: RelayId) -> Vec<(EventId, String)> {
    let rows = samples_of(db, relay).await;
    one_each(db, &rows).await;
    (rows.into_iter())
        .filter(|s| s.claim == "deleted_target")
        .map(|s| (s.id, s.outcome))
        .collect()
}

/// Waits until `relay` has a closed session of each of the months from `since` on, and the outcomes of its checks.
async fn months_closed(role: &mut Role, db: &TempDb, relay: RelayId, since: &[u64]) {
    role.until("a session of each month", || async {
        let rows = super::asks::rows(db, relay).await;
        (since.iter()).all(|m| rows.iter().any(|(.., from, _)| from == m))
    })
    .await;
}

/// Every session of `relay` ended `ok`, but one that the stop of the role cut.
pub(super) async fn ends_ok(db: &TempDb, relay: RelayId) {
    let mut rows = super::asks::rows(db, relay).await;
    let last = rows.pop().unwrap();
    assert!(["ok", "interrupted"].contains(&last.1.as_str()), "{last:?}");
    assert!(
        rows.iter().all(|(_, status, ..)| status == "ok"),
        "{rows:?}"
    );
}

// spot::deleted_target_after_request. Property: the first history session of a relay that starts at least 1 h after the
// relay gave a deletion request asks the target of the request once by id, after its checks, and `samples` has its row
// of claim `deleted_target`; the session ends as without it. A paged and a NIP-77 replay relay gave an event 3 h ago and
// its author's kind 5 for it 2 h ago, and serve both. A third relay gave the event, and the request only now: it is not
// asked. Restricted: the request names a kind 1059 too, which no relay is asked for. Oracles: the request log of each replay relay; `samples` and
// `sessions FINAL`, read with SQL of these tests; docs/spec/collect.md#spot-checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_target_after_request() {
    let db = crate::record::database().await;
    let target = shown_at(NOV_1 + 86_400);
    let wrap = of_kinds(&[1059], NOV_1 + 86_000).remove(0);
    let request = deletion(0, NOV_1 + 90_000, &[&target, &wrap]);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: vec![target.clone(), wrap.clone(), request.clone()],
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![
            ReplayClass::Paged,
            ReplayClass::Nip77(Nip77::default()),
            ReplayClass::Paged,
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let classes = [Class::Paged, Class::Nip77, Class::Paged];
    for (((relay, _), class), i) in relays.iter().zip(classes).zip(0..) {
        write_class(&db, *relay, class).await;
        let mut given = vec![(&target, *relay, 180), (&wrap, *relay, 180)];
        given.extend((i < 2).then_some((&request, *relay, 120)));
        given_ago(&db, &given).await;
    }
    let mut role = Role::start(&db, &relays, NOV_1).await;
    for (relay, _) in &relays {
        months_closed(&mut role, &db, *relay, &[NOV_1]).await;
    }
    role.stop().await;
    for (i, (relay, _)) in relays.iter().enumerate() {
        let served = [(target.id, "served".to_owned())];
        let due = usize::from(i < 2);
        assert_eq!(targets_of(&db, *relay).await, served[..due], "relay {i}");
        assert_eq!(times_asked(&net, i, &target.id), due, "relay {i}");
        assert_eq!(times_asked(&net, i, &wrap.id), 0, "relay {i}");
        ends_ok(&db, *relay).await;
    }
}

// spot::deleted_target_outcomes. Property: the row of a target says what the relay did with the request: `served`,
// `not_served` or, when it refused the request, `not_checkable`; none of the three changes the end of the session. The
// target lies in the first month that the session walks, so the check of the walk could sample it as a known id that two
// of the relays left out: it is asked once all the same, and has one row. The one that the walk missed and that the relay
// does not serve is gone, as such a known id is. Hostile: the third relay refuses that one
// request with `CLOSED auth-required:`. Oracles: `samples` and `sessions FINAL`, read with SQL of these tests;
// docs/spec/collect.md#spot-checks, the table of the outcomes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_target_outcomes() {
    let db = crate::record::database().await;
    let target = shown_at(DEC_1 + 86_400);
    let request = deletion(0, DEC_1 + 90_000, &[&target]);
    let mut nets = Vec::new();
    let mut relays = Vec::new();
    for how in 0..3 {
        let holds = if how == 0 {
            vec![&target, &request]
        } else {
            vec![&request]
        };
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus: holds.into_iter().cloned().collect(),
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![ReplayClass::Paged],
            served_log: None,
        })
        .await
        .unwrap();
        let id = hex::encode(target.id.0);
        let port = front(net.addr(0), move |text| {
            if how == 2 && by_id(text) && text.contains(&id) {
                closed(text, "auth-required: not this one")
            } else {
                Up::Pass(text.to_owned())
            }
        })
        .await;
        let (relay, url) = fronted(&db, port, Class::Paged).await;
        given_ago(&db, &[(&target, relay, 180), (&request, relay, 120)]).await;
        relays.push((relay, url));
        nets.push(net);
    }
    let mut role = Role::start(&db, &relays, DEC_1).await;
    for (relay, _) in &relays {
        months_closed(&mut role, &db, *relay, &[DEC_1]).await;
    }
    role.stop().await;
    for ((relay, _), outcome) in relays.iter().zip(["served", "not_served", "not_checkable"]) {
        assert_eq!(
            targets_of(&db, *relay).await,
            [(target.id, outcome.to_owned())]
        );
        let rows = samples_of(&db, *relay).await;
        assert_eq!(rows.iter().filter(|s| s.id == target.id).count(), 1);
        let gone: Vec<String> = db
            .clickhouse()
            .query("SELECT lower(hex(id)) FROM transitions WHERE relay = ? AND state = 'gone'")
            .bind(relay.0)
            .fetch_all()
            .await
            .unwrap();
        let is_gone = (outcome == "not_served").then(|| hex::encode(target.id.0));
        assert_eq!(gone, Vec::from_iter(is_gone), "{outcome}");
        ends_ok(&db, *relay).await;
    }
}

// spot::deleted_target_once. Property: the targets of a request are asked once and at the right time: a request that the
// relay gave 59 min ago (A) asks nothing; the sessions after the one that asked (B, also those of a role that starts
// again) ask nothing; of 30 due targets (C) a session asks 20; and a kind 5 of another author (D) has no target. Four
// paged replay relays, which hold every event. Oracles: the request log of each replay relay and `samples`, read with
// SQL of these tests; docs/spec/collect.md#spot-checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleted_target_once() {
    let db = crate::record::database().await;
    let targets: Vec<Event> = (0..30).map(|i| shown_at(NOV_1 + 86_400 + 60 * i)).collect();
    let every: Vec<&Event> = targets.iter().collect();
    let one = deletion(0, NOV_1 + 200_000, &[&targets[0]]);
    let all = deletion(0, NOV_1 + 200_001, &every);
    let foreign = deletion(1, NOV_1 + 200_002, &[&targets[0]]);
    let of = [(&one, 59), (&one, 120), (&all, 120), (&foreign, 120)];
    let mut corpus = targets.clone();
    corpus.extend([&one, &all, &foreign].map(Event::clone));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 4,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 4],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    for ((relay, _), (request, ago)) in relays.iter().zip(of) {
        write_class(&db, *relay, Class::Paged).await;
        let mut copies: Vec<_> = targets.iter().map(|e| (e, *relay, 180)).collect();
        copies.push((request, *relay, ago));
        given_ago(&db, &copies).await;
    }
    for months in [&HISTORY[..2], &HISTORY[..4]] {
        let since = months[months.len() - 1];
        let mut role = Role::start(&db, &relays, since).await;
        for (relay, _) in &relays {
            months_closed(&mut role, &db, *relay, months).await;
        }
        role.stop().await;
    }
    let mut asked = Vec::new();
    for (relay, _) in &relays {
        let rows = targets_of(&db, *relay).await;
        assert!(
            rows.iter().all(|(_, outcome)| outcome == "served"),
            "{rows:?}"
        );
        asked.push(rows.len());
    }
    assert_eq!(asked, [0, 1, 20, 0]);
    for (i, n) in asked.into_iter().enumerate() {
        let times: usize = targets.iter().map(|e| times_asked(&net, i, &e.id)).sum();
        assert_eq!(times, n, "relay {i}");
    }
}
