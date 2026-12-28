//! The memory of the lists of history's sessions (docs/spec/flow.md#history-memory): the parts of the walks and of the
//! NIP-77 sessions, what a session gives back at its end, and the hold of the cgroup, in which no session starts.

use bigbrotr_core::Class;
use bigbrotr_replay::fixtures;

use super::asks::{runner_alone, write_class};
use super::*;
use crate::collect::memory::tests::Cgroup;

const DAY: u64 = 86_400;
/// 2023-11-16 00:00 UTC: the middle of the month.
const NOV_16: u64 = NOV_1 + 15 * DAY;

fn event(created_at: u64, n: u64) -> Event {
    let keys = fixtures::keys();
    let content = format!("{created_at} {n}");
    fixtures::signed(&keys[0], created_at, Kind(1), Vec::new(), content)
}

/// A paged and a NIP-77 replay relay that hold `events`, with their class probed.
async fn two_relays(
    db: &TempDb,
    events: &[Event],
) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>) {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.to_vec(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(db, &net).await;
    write_class(db, relays[0].0, Class::Paged).await;
    write_class(db, relays[1].0, Class::Nip77).await;
    (net, relays)
}

/// The log lines `what` of the runner so far, in order: the plan step and the number fields.
pub(super) fn lines(role: &Role, what: &str) -> Vec<(u64, BTreeMap<&'static str, u64>)> {
    told(&role.tapped, what)
}

pub(super) fn told(tapped: &Mutex<Tapped>, what: &str) -> Vec<(u64, BTreeMap<&'static str, u64>)> {
    let tapped = tapped.lock().unwrap();
    let of_it = tapped.log.iter().filter(|(_, message, _)| message == what);
    of_it.map(|(step, _, f)| (*step, f.clone())).collect()
}

/// Waits until each relay has a closed session over every second since 2023-11 and a sighting of each event, and stops
/// the role.
async fn covered_november(
    db: &TempDb,
    mut role: Role,
    relays: &[(RelayId, RelayUrl)],
    events: &[Event],
) {
    let of: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    covered(db, &mut role, &of, NOV_1).await;
    let ids = hex_ids(events);
    role.until("a sighting of each event on each relay", || async {
        let mut all = true;
        for r in &of {
            all &= sighted(db, *r).await == ids;
        }
        all
    })
    .await;
    role.stop().await;
}

// room::little_memory_for_the_sessions. Property: with no memory for the lists of the sessions, history still covers the
// month: a piece of a NIP-77 session has room for 4,000 ids, however little is left, and never for more. 6,000 events of
// 2023-11 that nobody stored, on a paged and on a NIP-77 relay; hostile to the account: the record has none of them, so
// each id waits for its body. The actor asks for the whole month in one piece. Race: both relays are ready at the first
// step. Sources of truth: docs/spec/flow.md#history-memory; the pieces that the stage took; `sessions FINAL` and
// `sightings`, read with the SQL of this file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn little_memory_for_the_sessions() {
    let db = TempDb::new().await;
    let days = (0..30).map(|d| NOV_1 + d * DAY);
    let events: Vec<Event> = days
        .flat_map(|day| (0..200).map(move |n| event(day + n * 400, n)))
        .collect();
    let (_net, relays) = two_relays(&db, &events).await;
    let wiring = || Wiring {
        room: 0,
        piece_first: u64::MAX,
        ..Wiring::default()
    };
    // Only the NIP-77 relay first: the bodies of the walk would leave it nothing to ask.
    let role = Role::start_with(&db, &relays[1..], NOV_1, wiring()).await;
    let tapped = Arc::clone(&role.tapped);
    covered_november(&db, role, &relays[1..], &events).await;
    let pieces = tapped.lock().unwrap().pieces.clone();
    assert!(pieces.iter().all(|ids| *ids <= 4_000), "{pieces:?}");
    assert!(pieces.iter().any(|ids| *ids > 1_000), "{pieces:?}");
    let role = Role::start_with(&db, &relays, NOV_1, wiring()).await;
    covered_november(&db, role, &relays, &events).await;
}

// room::sets_that_are_read_start_the_next. Property: the sessions that found no room beside the sets in the making start
// when those are read, not at the next tick: with a tick a day, one step of the plan gives each of 16 relays its session.
// Restricted: the sets of the first step take the most ids that they could have, so not half of the relays fit, and each
// set then has one id. Source of truth: docs/spec/flow.md#history-memory (rule 4); the sessions that the actors opened; by
// hand: the NIP-77 part is 6 MB of 8 MB, the first set takes 1.75 MB of it, and a quarter stays free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sets_that_are_read_start_the_next() {
    const RELAYS: usize = 16;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month(),
        relays: RELAYS,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        write_class(&db, *relay, Class::Nip77).await;
    }
    let wiring = Wiring {
        room: 8_000_000,
        // The step of each set that is read moves the clock too: the first relays would be due again before the last
        // start.
        step_s: 1,
        every: Duration::from_secs(86_400),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("a session of each relay", || {
        let opened = &tapped.lock().unwrap().opened;
        let of: BTreeSet<RelayId> = opened.iter().map(|(relay, _)| *relay).collect();
        async move { of.len() == RELAYS }
    })
    .await;
    let first = tapped.lock().unwrap().opened[0].1;
    let at_once = lines(&role, "history session starts");
    let at_once = at_once.iter().filter(|(step, _)| *step == first).count();
    assert!(at_once < RELAYS / 2, "{at_once} sessions of the first step");
    role.stop().await;
}

/// A replay relay of a server of its own, with its class probed.
async fn a_relay(
    db: &TempDb,
    i: usize,
    corpus: Vec<Event>,
    class: Class,
    hostile: Option<bigbrotr_replay::Hostile>,
) -> (bigbrotr_replay::Handle, (RelayId, RelayUrl)) {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: usize::from(hostile.is_none()),
        rate: Rate::off(),
        hostile: hostile.into_iter().collect(),
        classes: vec![match class {
            Class::Nip77 => ReplayClass::Nip77(Nip77::default()),
            _ => ReplayClass::Paged,
        }],
        served_log: None,
    })
    .await
    .unwrap();
    let url = canonical(&format!("ws://r{i}.replay.test:{}", net.addr(0).port())).unwrap();
    let id = db.store().relay_id(&url, "operator").await.unwrap();
    write_class(db, id, class).await;
    (net, (id, url))
}

/// Waits until a history session covers each second of `[from, SETTLED)` of each of `relays`.
async fn covered(db: &TempDb, role: &mut Role, relays: &[RelayId], from: u64) {
    role.until("a session over each second", || async {
        let written = written(db).await;
        let whole = |r: &RelayId| written.get(&r.0).is_some_and(|w| holds(w, from, SETTLED));
        relays.iter().all(whole)
    })
    .await;
}

// room::slow_bodies_stop_no_other_relay. Property: three NIP-77 relays that name 2,000 new ids each and then give no
// body stop no other relay: beside their sessions, a paged and a fourth NIP-77 relay cover three months. Each of the
// three holds the 64 B of the 4,000 ids that a session always has room for, and no more. Hostile: none of their bodies
// reaches the stage. Race: the five are ready at the same step. Source of truth: docs/spec/flow.md#history-memory (rules
// 1 to 4), `sessions FINAL`, 4,000 × 64 B by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_bodies_stop_no_other_relay() {
    let db = TempDb::new().await;
    // No body of one of them comes from another.
    let named = synthetic_at(6_000, DEC_1 + DAY);
    let (mut nets, mut relays, mut hold_from) = (Vec::new(), Vec::new(), Vec::new());
    for (i, own) in named.chunks(2_000).enumerate() {
        let (net, relay) = a_relay(&db, i, own.to_vec(), Class::Nip77, None).await;
        hold_from.extend(own.iter().map(|e| (relay.0, Trigger::Copy(e.id))));
        nets.push(net);
        relays.push(relay);
    }
    let slow: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    let (_paged, paged) = a_relay(&db, 3, one_a_month(), Class::Paged, None).await;
    let (_neg, neg) = a_relay(&db, 4, one_a_month(), Class::Nip77, None).await;
    let others = [paged.0, neg.0];
    relays.extend([paged, neg]);
    let wiring = Wiring {
        room: 3_500_000,
        hold_from,
        // At a longer step a revisit of the two others is nearly always under way, and the last wait of this test wants
        // a moment with none.
        step_s: 60,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[1], wiring).await;
    let (account, tapped) = (role.account.clone(), Arc::clone(&role.tapped));
    role.until("no body of the three comes", || async {
        let tapped = tapped.lock().unwrap();
        let waits = |r: &RelayId| tapped.held_from.iter().any(|(of, _)| of == r);
        slow.iter().all(waits)
    })
    .await;
    covered(&db, &mut role, &others, HISTORY[1]).await;
    role.until("the ids of the three slow sessions alone", || {
        let held = [Lists::Walks, Lists::Neg].map(|of| account.lists(of));
        async move { held == [0, 3 * 4_000 * 64] }
    })
    .await;
    for relay in slow {
        role.release(relay);
    }
    role.stop().await;
}

// room::no_relay_waits_for_another (#2655). Property: four things that take longer than the test hold no other relay: a
// walk whose spot check gets no answer, a session that never ends its month, the read of a local set, and a relay with
// more ids in one day than a piece may have. A paged and a NIP-77 relay beside them go down to their oldest event, and
// the relay of the large day covers it too, in pieces. Hostile: the first two relays. Race: the six are ready at the same
// step. Restricted: a part of 3.5 MB. Source of truth: docs/spec/product.md#principles, `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_relay_waits_for_another() {
    let db = TempDb::new().await;
    let day = synthetic_at(10_000, DEC_1 + DAY);
    let (_a, checked) = a_relay(&db, 0, one_a_month(), Class::Paged, None).await;
    let stuck = synthetic_at(60, DEC_1 + 2 * DAY);
    let (_b, stuck) = a_relay(&db, 1, stuck, Class::Nip77, None).await;
    let (_c, large) = a_relay(&db, 2, day.clone(), Class::Nip77, None).await;
    let (_d, paged) = a_relay(&db, 3, one_a_month(), Class::Paged, None).await;
    let (_e, neg) = a_relay(&db, 4, one_a_month(), Class::Nip77, None).await;
    let (slow, others) = ([checked.0, stuck.0], [paged.0, neg.0]);
    let large_day = large.0;
    let wiring = Wiring {
        // Two walks at once: with less, the one that waits for its check would hold the room of the other.
        room: 3_500_000,
        hold_from: vec![
            (checked.0, Trigger::Check(START_S - 3_601)),
            (stuck.0, Trigger::Need),
        ],
        slow_read: true,
        ..Wiring::default()
    };
    let relays = [checked, stuck, large, paged, neg];
    let mut role = Role::start_with(&db, &relays, HISTORY[1], wiring).await;
    let piece = role.account.of_piece();
    assert!(u64::try_from(day.len()).unwrap() > piece, "{piece}");
    covered(&db, &mut role, &others, HISTORY[1]).await;
    covered(&db, &mut role, &[large_day], HISTORY[1]).await;
    for relay in slow {
        assert_eq!(ends(&role.tapped, relay), [], "{relay:?} is not held");
        role.release(relay);
    }
    role.stop().await;
}

// room::slow_walks_stop_no_nip77_relay. Property: three paged relays whose walks do not end hold no more than half of
// the room, so two of them walk, and a NIP-77 relay beside them covers three months. Hostile: the walks never end. Race:
// the walks come first in the plan. Restricted: room for four walks, and the NIP-77 session brings a local set. Source of
// truth: docs/spec/flow.md#history-memory (rules 1 and 2), `sessions FINAL`, 100 pages × 500 × 16 B by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_walks_stop_no_nip77_relay() {
    let db = TempDb::new().await;
    let mut nets = Vec::new();
    let mut relays = Vec::new();
    for i in 0..3 {
        let (net, relay) = a_relay(&db, i, one_a_month(), Class::Paged, None).await;
        nets.push(net);
        relays.push(relay);
    }
    let slow: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    let events = [one_a_month(), synthetic_at(100, NOV_16)].concat();
    let (_net, neg) = a_relay(&db, 3, events.clone(), Class::Nip77, None).await;
    let own: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, neg.0)).collect();
    sightings_by_writer(&db, &own).await;
    relays.push(neg.clone());
    let wiring = Wiring {
        room: 4 * 800_000,
        hold_from: slow
            .iter()
            .map(|r| (*r, Trigger::Check(START_S - 3_601)))
            .collect(),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[1], wiring).await;
    covered(&db, &mut role, &[neg.0], HISTORY[1]).await;
    assert_eq!(role.account.lists(Lists::Walks), 2 * 800_000);
    for relay in slow {
        role.release(relay);
    }
    role.stop().await;
}

/// The final statuses that the runner gave the sessions of `relay` so far, in order.
fn ends(tapped: &Mutex<Tapped>, relay: RelayId) -> Vec<Status> {
    let tapped = tapped.lock().unwrap();
    let of = tapped.ended.iter().filter(|(r, ..)| *r == relay);
    of.map(|(_, status, _)| *status).collect()
}

// room::hold_starts_no_session. Property: from the look that finds the memory of the cgroup over the line no session of
// history starts, and the three that run go on: a body request, a reconciliation and a walk of three relays that give no
// answer, then their answers while the hold lasts. They cover their windows, whole. The fast relay, whose
// first session comes after the hold, covers three months then. Hostile: the three relays. Race: the hold comes while
// the three sessions run. Source of truth: docs/spec/flow.md#history-memory ("The hold"), the log of the runner,
// `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_starts_no_session() {
    let db = TempDb::new().await;
    let named = synthetic_at(60, DEC_1 + DAY);
    let (_a, bodies) = a_relay(&db, 0, named.clone(), Class::Nip77, None).await;
    let others = synthetic_at(60, DEC_1 + 2 * DAY);
    let (_b, neg) = a_relay(&db, 1, others, Class::Nip77, None).await;
    let (_c, walk) = a_relay(&db, 2, one_a_month(), Class::Paged, None).await;
    let relays = [bodies, neg, walk];
    let ids = [0, 1, 2].map(|i: usize| relays[i].0);
    let [bodies, neg, walk] = ids;
    let mut hold_from: Vec<(RelayId, Trigger)> = named
        .iter()
        .map(|e| (bodies, Trigger::Copy(e.id)))
        .collect();
    hold_from.push((neg, Trigger::Need));
    hold_from.push((walk, Trigger::Check(START_S - 3_601)));
    let wiring = Wiring {
        hold_from,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[1], wiring).await;
    let (tapped, steps) = (Arc::clone(&role.tapped), Arc::clone(&role.steps));
    role.until("three relays that do not answer", || {
        let held = &tapped.lock().unwrap().held_from;
        let stands = |r: &RelayId| held.iter().any(|(of, _)| of == r);
        let all = ids.iter().all(stands);
        async move { all }
    })
    .await;
    let cgroup = Cgroup::new("hold");
    let guard = memory::Guard::new(role.account.clone(), cgroup.0.clone());
    cgroup.write(900, 0, "1000");
    assert!(guard.judge().is_some() && guard.held());
    for relay in ids {
        role.release(relay);
    }
    role.until("the end of the three sessions", || {
        let ended = ids.iter().all(|r| !ends(&tapped, *r).is_empty());
        async move { ended }
    })
    .await;
    // A step that started before the hold can still start a session.
    let at = steps.load(Ordering::SeqCst);
    let past = async |role: &mut Role, n: u64| {
        role.until("the steps of the plan", || {
            let step = steps.load(Ordering::SeqCst);
            async move { step >= n }
        })
        .await;
    };
    past(&mut role, at + 2).await;
    let started = || told(&tapped, "history session starts").len();
    let of_them = started();
    past(&mut role, at + 6).await;
    assert_eq!(started(), of_them, "a session starts in the hold");
    for relay in ids {
        assert_eq!(ends(&tapped, relay)[0], Status::Ok, "{relay:?}");
    }
    cgroup.write(100, 0, "1000");
    assert!(guard.judge().is_some() && !guard.held());
    covered(&db, &mut role, &ids, HISTORY[1]).await;
    role.stop().await;
}

// room::local_set_counts_once. Property: while a NIP-77 session reconciles, the account holds its local set once, 40 B
// an id, beside the 64 B of each of the 4,000 ids that it can always hold. The relay has 500 ids of the set and 10 new ones. Restricted: collect reads
// nothing of the relay from its need list on, so the session does not end. Source of truth:
// docs/spec/flow.md#history-memory ("In the account"), 500 × 40 B and 4,000 × 64 B by hand; that the actor has one set in
// memory: `net::neg`, `pieces_read_the_local_set_in_place`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_set_counts_once() {
    let db = TempDb::new().await;
    let all = synthetic_at(510, DEC_1 + DAY);
    let (_net, relay) = a_relay(&db, 0, all.clone(), Class::Nip77, None).await;
    let own = all[..500].iter().map(|e| (e, relay.0));
    sightings_by_writer(&db, &own.collect::<Vec<_>>()).await;
    let wiring = Wiring {
        hold_from: vec![(relay.0, Trigger::Need)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, std::slice::from_ref(&relay), DEC_1, wiring).await;
    let (account, tapped) = (role.account.clone(), Arc::clone(&role.tapped));
    role.until("the need list of the session", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    assert_eq!(account.lists(Lists::Neg), 500 * 40 + 4_000 * 64);
    role.release(relay.0);
    covered(&db, &mut role, &[relay.0], DEC_1).await;
    role.stop().await;
}

// room::step_in_a_hold_starts_nothing. Property: a step of the plan in a hold starts no session and reads no set, though
// history has credit and a relay is ready; the step after the hold does. Source of truth:
// docs/spec/flow.md#history-memory ("The hold").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn step_in_a_hold_starts_nothing() {
    let db = TempDb::new().await;
    let (net, relay) = a_relay(&db, 0, one_a_month(), Class::Paged, None).await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, Some(HISTORY[1])).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(CREDIT);
    let cgroup = Cgroup::new("step");
    let account = runner.parts.hub.account().clone();
    let guard = memory::Guard::new(account, cgroup.0.clone());
    cgroup.write(900, 0, "1000");
    assert!(guard.judge().is_some() && guard.held());
    runner.step().await;
    assert_eq!((runner.coming.len(), runner.runs.len()), (0, 0));
    cgroup.write(100, 0, "1000");
    assert!(guard.judge().is_some() && !guard.held());
    runner.step().await;
    assert!(runner.runs.values().all(|r| r.relay == relay.0) && !runner.runs.is_empty());
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// room::lists_leave_with_their_holder. Property: a NIP-77 session holds its local set and the ids of its open piece, and
// nothing after its final row. 500 ids of the relay are in its local set and 5,000 are new, more than those that a
// session always has room for. Restricted: no body comes until the test has read the account. Source of truth:
// docs/spec/flow.md#history-memory ("In the account"), 500 × 40 B and 5,000 × 64 B by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lists_leave_with_their_holder() {
    let db = TempDb::new().await;
    let all = synthetic_at(5_500, DEC_1 + DAY);
    let (_net, relay) = a_relay(&db, 0, all.clone(), Class::Nip77, None).await;
    let own = all[..500].iter().map(|e| (e, relay.0));
    sightings_by_writer(&db, &own.collect::<Vec<_>>()).await;
    let wiring = Wiring {
        hold_from: vec![(relay.0, Trigger::Bodies(1))],
        piece_first: u64::MAX,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, std::slice::from_ref(&relay), DEC_1, wiring).await;
    let (account, tapped) = (role.account.clone(), Arc::clone(&role.tapped));
    role.until("the session waits for its bodies", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    assert_eq!(account.lists(Lists::Neg), 500 * 40 + 5_000 * 64);
    role.release(relay.0);
    covered(&db, &mut role, &[relay.0], DEC_1).await;
    role.until("no list left", || {
        let held = account.lists(Lists::Neg);
        async move { held == 0 }
    })
    .await;
    role.stop().await;
}

// room::queued_session_leaves_with_its_actor. Property: a walk that waits in the queue of its actor when the relay is
// blocked leaves the account and has no row in `sessions`, and once the relay is active again its next walk starts.
// Hostile: a relay of 300 B/s, so the body request of a refetch that runs before the walk lasts. Race: the block comes
// while the walk is started and not begun. Source of truth: docs/spec/flow.md#history-memory ("A list leaves the account
// when its holder ends"), `sessions` read with SQL, the log of the runner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_session_leaves_with_its_actor() {
    let db = TempDb::new().await;
    let bodies = synthetic_at(100, NOV_1 - 1_000 * DAY);
    let hostile = bigbrotr_replay::Hostile::Slow { bytes_per_s: 300 };
    let (_net, relay) = a_relay(&db, 0, bodies.clone(), Class::Paged, Some(hostile)).await;
    refetch::ask(&db, relay.0, &bodies).await;
    let wiring = Wiring::default();
    let mut role =
        Role::start_with(&db, std::slice::from_ref(&relay), NOV_1 - 150 * DAY, wiring).await;
    let account = role.account.clone();
    let (steps, tapped) = (Arc::clone(&role.steps), Arc::clone(&role.tapped));
    // The walks that started and did not begin, once the same one waits for three steps: it is in the queue.
    let mut since = None;
    role.until("a walk in the queue of the actor", || {
        let tapped = tapped.lock().unwrap();
        let started = |l: &&(u64, String, _)| l.1 == "history session starts";
        let started = tapped.log.iter().filter(started).count();
        let step = steps.load(Ordering::SeqCst);
        since = (started > tapped.opened.len()).then_some(match since {
            Some((n, at)) if n == started => (n, at),
            _ => (started, step),
        });
        let waits = since.is_some_and(|(_, at)| step >= at + 3);
        async move { waits }
    })
    .await;
    assert_eq!(account.lists(Lists::Walks), 800_000);
    let queued = lines(&role, "history session starts").last().unwrap().1["session"];
    let state = |to: &'static str| {
        let client = db.postgres();
        async move {
            let relay = i32::try_from(relay.0.0).unwrap();
            let set = "UPDATE relay SET state = $1 WHERE id = $2";
            client.execute(set, &[&to, &relay]).await.unwrap();
        }
    };
    state("blocked").await;
    role.until("nothing of the blocked relay in the account", || {
        let held = account.lists(Lists::Walks);
        async move { held == 0 }
    })
    .await;
    let rows = "SELECT count() FROM sessions WHERE id = ?";
    let rows = db.clickhouse().query(rows).bind(queued);
    assert_eq!(rows.fetch_one::<u64>().await.unwrap(), 0);
    state("active").await;
    role.until("a walk of the relay that is back", || {
        let next = told(&tapped, "history session starts");
        let next = next.last().unwrap().1["session"];
        async move { next > queued }
    })
    .await;
    role.stop().await;
}

async fn state(db: &TempDb, relay: RelayId, to: &str) {
    let relay = i32::try_from(relay.0).unwrap();
    let set = "UPDATE relay SET state = $1 WHERE id = $2";
    db.postgres().execute(set, &[&to, &relay]).await.unwrap();
}

/// Stops the session of the relay in its piece: a pause of its host that ends in `for_s` of the plan.
async fn stops(role: &mut Role, (relay, url): &(RelayId, RelayUrl), for_s: u64) {
    let tapped = Arc::clone(&role.tapped);
    role.until("a session in its piece", || async {
        let held = &tapped.lock().unwrap().held_from;
        held.iter().any(|(of, _)| of == relay)
    })
    .await;
    let until_s = role.plan_s(role.steps()) + for_s;
    let pause = Pause {
        until_ms: i64::try_from(until_s * 1_000).unwrap(),
        wait_s: u32::try_from(for_s).unwrap(),
    };
    role.table.pause(url, pause);
    role.release(*relay);
    role.until("the end of the session", || async {
        tapped.lock().unwrap().compared.contains(relay)
    })
    .await;
}

// room::waiting_relays_stop_no_other_relay. Property: what the stopped sessions of three relays left, whose hosts are in a
// pause of 50 min, stops no other relay: three more get a NIP-77 session each beside them, and only as much leaves as these
// need, the oldest first. Restricted: a part of 1.8 MB, of which 450 kB stay free at a start. A stopped session left 4,000
// ids, 260 kB with the hashes of those that it asked; a running one holds 256 kB and starts with 512 kB. So the second and
// the third each need the room of one stopped session, and neither is alone in its kind. Hostile: none of the first three
// answers, and none of the others ends. Race: the first of the others takes 450 kB for its set until that is read, which
// costs no stopped session its ids. Source of truth:
// docs/spec/flow.md#history-memory (rules 2 and 5), the sums by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_relays_stop_no_other_relay() {
    let db = TempDb::new().await;
    let named = synthetic_at(12_000, DEC_1 + DAY);
    let mut own = super::own::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    for ids in named.chunks(4_000) {
        own.add(&db, ids, nip77, None).await;
    }
    for events in synthetic_at(30, DEC_1 + 2 * DAY).chunks(10) {
        let relay = own.add(&db, events, nip77, None).await;
        state(&db, relay, "blocked").await;
    }
    for (relay, _) in &own.relays {
        write_class(&db, *relay, Class::Nip77).await;
    }
    let (wait, others) = own.relays.split_at(3);
    let mut hold_from: Vec<_> = wait.iter().map(|(r, _)| (*r, Trigger::Bodies(1))).collect();
    hold_from.extend(others.iter().map(|(r, _)| (*r, Trigger::Need)));
    let wiring = Wiring {
        room: 2_400_000,
        hold_from,
        piece_first: u64::MAX,
        // The pause outlasts the test.
        step_s: 5,
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, DEC_1, wiring).await;
    let (board, tapped) = (role.board.clone(), Arc::clone(&role.tapped));
    for relay in wait {
        stops(&mut role, relay, 3_000).await;
    }
    role.until("the ids of the three", || async {
        board.all_waiting() == 3 * 4_000
    })
    .await;
    for (relay, _) in others {
        state(&db, *relay, "active").await;
    }
    role.until("a session of each other relay", || async {
        let opened = &tapped.lock().unwrap().opened;
        (others.iter()).all(|(r, _)| opened.iter().any(|(of, _)| of == r))
    })
    .await;
    role.until("the ids of the last one that waits", || async {
        board.all_waiting() == 4_000
    })
    .await;
    assert!(wait.iter().all(|(_, url)| role.table.paused(url).is_some()));
    for (relay, _) in others {
        role.release(*relay);
    }
    role.stop().await;
}

// room::what_nobody_goes_on_with_leaves. Property: what a stopped session left leaves the account and the board when no
// session goes on with it soon: that of a relay which falls to `paged`, and that of a relay whose host has a pause of 2 h,
// at the next step and not at its end. The actor hears of it: after the pause the next session compares the window from
// the top and covers it, and none ends `interrupted` for a piece that is gone. Source of truth: docs/spec/collect.md#nip77
// ("An open piece"); `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_nobody_goes_on_with_leaves() {
    let db = TempDb::new().await;
    let mut own = super::own::Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let events = synthetic_at(2_400, DEC_1 + DAY);
    for events in events.chunks(1_200) {
        let relay = own.add(&db, events, nip77, None).await;
        write_class(&db, relay, Class::Nip77).await;
    }
    let (falls, waits) = (own.relays[0].clone(), own.relays[1].clone());
    let both = [falls.0, waits.0];
    let wiring = Wiring {
        hold_from: both.map(|r| (r, Trigger::Bodies(1))).to_vec(),
        piece_first: u64::MAX,
        step_s: 60,
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, DEC_1, wiring).await;
    let (account, board) = (role.account.clone(), role.board.clone());
    stops(&mut role, &falls, 600).await;
    write_class(&db, falls.0, Class::Paged).await;
    stops(&mut role, &waits, 7_200).await;
    role.until("no id of the two", || async {
        (account.lists(Lists::Neg), board.all_waiting()) == (0, 0)
    })
    .await;
    assert!(role.table.paused(&waits.1).is_some());
    covered(&db, &mut role, &both, DEC_1).await;
    role.stop().await;
    for (relay, events) in both.into_iter().zip(events.chunks(1_200)) {
        let seen = super::own::seen(&db, relay, "req").await;
        assert_eq!(
            seen,
            super::hex_ids(events),
            "{relay:?}: covered without a body"
        );
    }
    let rows = super::walk::sessions(&db, waits.0).await;
    let of = |status: &str| rows.iter().filter(|r| r.0 == status).count();
    assert_eq!((of("refused"), of("interrupted")), (1, 0), "{rows:?}");
}
