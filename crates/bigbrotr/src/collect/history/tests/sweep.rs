//! The room of each relay in the sweep and in `wanted`, and the rows that leave as the bodies come
//! (docs/spec/collect.md#sweep, #slow-request; docs/spec/flow.md#wanted-share), through the role: `wanted`, the
//! sightings and the sessions are read with SQL of this test, the requests are those that the replay relays count.

use super::neg::{ONE_TURN, want_made_up, wanted_rows};
use super::relays::set_state;
use super::*;

/// History asks nothing of its own: it goes back to a second after the plan's clock.
const NO_HISTORY: u64 = START_S + 200 * 86_400;
/// `Setup::slow` in the tests with late requests: less than a step of the plan.
const SLOW: Duration = Duration::from_secs(60);
/// One event in about 5 s: 500 of them take 40 min, and the relay is never silent.
const TRICKLE: Hostile = Hostile::Slow { bytes_per_s: 100 };

/// The plan takes its first step, and then those of `Role::step` only.
fn by_step() -> Wiring {
    Wiring {
        every: Duration::from_secs(86_400),
        ..Wiring::default()
    }
}

/// Replay relays each with an address, a host name and a corpus of its own, so no cap or pause of one is of another.
/// The class of a paged one says that it walks no history: only the sweep asks it.
#[derive(Default)]
pub(super) struct Own {
    pub(super) nets: Vec<bigbrotr_replay::Handle>,
    pub(super) relays: Vec<(RelayId, RelayUrl)>,
}

impl Own {
    pub(super) async fn add(
        &mut self,
        db: &TempDb,
        corpus: &[Event],
        class: ReplayClass,
        hostile: Option<Hostile>,
    ) -> RelayId {
        let i = self.nets.len();
        // The ids that it announces and does not have are made at its start.
        let at_start = matches!(
            hostile,
            Some(Hostile::Advertise { .. } | Hostile::AdvertisePopular | Hostile::Withhold { .. })
        );
        let config = Config {
            corpus: corpus.to_vec(),
            relays: usize::from(!at_start),
            rate: Rate::off(),
            hostile: hostile.clone().filter(|_| at_start).into_iter().collect(),
            classes: vec![class],
            served_log: None,
        };
        let net = bigbrotr_replay::Server::spawn_on(own_address(i), config)
            .await
            .unwrap();
        if !at_start {
            net.set_hostile(0, hostile).unwrap();
        }
        let url = canonical(&format!("ws://r{i}{OWN_ADDRESS}:{}", net.addr(0).port())).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        if matches!(class, ReplayClass::Paged) {
            asks::write_class(db, relay, Class::Live).await;
        }
        self.nets.push(net);
        self.relays.push((relay, url));
        relay
    }

    /// The ids that relay `i` was asked, one set for each request.
    pub(super) fn asked(&self, i: usize) -> Vec<BTreeSet<EventId>> {
        asked_by_id(&self.nets[i], 0)
    }
}

pub(super) async fn want(db: &TempDb, relay: RelayId, events: &[Event]) {
    let ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
    db.store()
        .want(relay, SystemTime::now(), &ids)
        .await
        .unwrap();
}

/// The ids with a sighting of `relay` by `method`.
pub(super) async fn seen(db: &TempDb, relay: RelayId, method: &str) -> BTreeSet<String> {
    db.clickhouse()
        .query("SELECT DISTINCT lower(hex(id)) FROM sightings WHERE relay = ? AND toString(method) = ?")
        .bind(relay.0)
        .bind(method)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// Each of `events`, announced by `relay` before, has its row or its sighting: no announcement is lost. The rows are
/// read first, as a row goes only after its sighting.
async fn none_lost(db: &TempDb, relay: RelayId, events: &[Event]) {
    let rows = db
        .postgres()
        .query(
            "SELECT encode(id, 'hex'), attempts FROM wanted WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap();
    let mut kept: BTreeSet<String> = rows.iter().map(|r| r.get(0)).collect();
    let attempts: BTreeSet<i16> = rows.iter().map(|r| r.get(1)).collect();
    assert!(
        attempts.is_subset(&BTreeSet::from([0])),
        "a false attempt of {relay:?}: {attempts:?}"
    );
    kept.extend(sighted(db, relay).await);
    assert_eq!(kept, hex_ids(events), "an announcement of {relay:?}");
}

// Property: the rows of two relays that answer at once are gone in the first step of the plan, as fast with 20,000 rows
// of a relay that does not serve them as with none: the slow relay has at most four requests of ids open. The step
// count is the time here, as the plan's clock stands: with one room for all relays the slow one filled it, and the fast
// rows waited for steps that never come. Source of truth: `wanted`, and the ids that each page gave the fetch;
// docs/spec/collect.md#sweep. Hostile: a relay that answers nothing, and one that answers each request with an event
// that nobody asked for. Restricted: the rows of the three are mixed in the order of the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_relay_holds_only_its_own_room() {
    const EACH: usize = 3_000;
    const ROOM: u64 = 2_000;
    let corpus = synthetic(2 * EACH);
    for (hostile, slow_rows) in [
        (None, 0),
        (Some(Hostile::NoEose), 20_000),
        (Some(Hostile::Huge { bytes: 1_000 }), 20_000),
    ] {
        let db = TempDb::new().await;
        let mut own = Own::default();
        let slow = own.add(&db, &[], ReplayClass::Paged, hostile.clone()).await;
        want_made_up(&db, slow, slow_rows).await;
        let mut fast = Vec::new();
        for events in corpus.chunks(EACH) {
            let relay = own.add(&db, events, ReplayClass::Paged, None).await;
            want(&db, relay, events).await;
            fast.push(relay);
        }
        let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, by_step()).await;
        role.until("no row of the two fast relays", || async {
            wanted_rows(&db, fast[0]).await + wanted_rows(&db, fast[1]).await == 0
        })
        .await;
        assert_eq!(role.steps(), 1);
        for (relay, events) in fast.iter().zip(corpus.chunks(EACH)) {
            assert_eq!(seen(&db, *relay, "req").await, hex_ids(events));
        }
        if matches!(hostile, Some(Hostile::NoEose)) {
            let pages = role.tapped.lock().unwrap().pages.clone();
            let given: u64 = pages.iter().map(|(_, _, given)| given).sum();
            let fast = u64::try_from(corpus.len()).unwrap();
            assert_eq!(given, fast + ROOM, "{pages:?}");
            assert_eq!(own.asked(0).len(), 1);
            assert_eq!(wanted_rows(&db, slow).await, slow_rows);
        }
        role.stop().await;
    }
}

// Property: the rows of a NIP-77 session leave `wanted` as its bodies come, a request at a time, while the session goes
// on: the tap holds the end of its second request, and the 500 rows of the first one are gone then. Before, the rows of
// a session stood until its final row, so a long one held the whole table. Source of truth: `wanted` and `sessions
// FINAL`; docs/spec/collect.md#nip77, "When a body arrives". Race: the end of the first request goes to the stage while
// the second one is on its way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_leave_as_the_bodies_of_a_session_come() {
    let events = synthetic(1_500);
    let db = TempDb::new().await;
    let mut own = Own::default();
    let a = own
        .add(&db, &events, ReplayClass::Nip77(Nip77::default()), None)
        .await;
    let wiring = Wiring {
        hold_from: vec![(a, Trigger::Fetched)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the first body request held", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    role.until("the rows of its bodies gone", || async {
        wanted_rows(&db, a).await == 1_000
    })
    .await;
    assert!(november_neg(&db, a).await.is_none());
    none_lost(&db, a, &events).await;
    role.stop().await;
}

/// How a relay with open rows goes away.
#[derive(Clone, Copy, Debug)]
enum Goes {
    /// Out of the relays that collect reads.
    Dropped,
    /// Its host asks for a pause.
    Paused,
    /// It closes in the middle of the answer, and does not come back.
    Closed,
    /// It answers its request for too long.
    Late,
    /// The role stops cleanly, and the relay is gone when it starts again.
    Stopped,
}

// Property: the open rows of a relay that is dropped, paused, closed, late, or gone after a clean stop go to the other
// relay that announced the same ids, and no announcement is lost: each of the two has a sighting of each id. Source of
// truth: `wanted` and `sightings`; docs/spec/collect.md#sweep and #slow-request. Hostile: the first relay takes the
// request and answers nothing, closes in the middle of its answer, or writes one event in 5 s. Race: the rows of the
// second relay come while the first one has the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_rows_go_to_another_relay() {
    use Goes::*;
    let events = synthetic(600);
    for goes in [Dropped, Paused, Closed, Late, Stopped] {
        let db = TempDb::new().await;
        let mut own = Own::default();
        let (corpus, hostile) = match goes {
            Closed | Late => (&events[..], TRICKLE),
            _ => (&[][..], Hostile::NoEose),
        };
        let first = own
            .add(&db, corpus, ReplayClass::Paged, Some(hostile))
            .await;
        let second = own.add(&db, &events, ReplayClass::Paged, None).await;
        want(&db, first, &events).await;
        let wiring = |first_step| Wiring {
            slow: match goes {
                Late => SLOW,
                _ => Duration::MAX,
            },
            discovered: true,
            first_step,
            ..Wiring::default()
        };
        let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring(0)).await;
        role.until("the request of the first relay", || async {
            !own.asked(0).is_empty()
        })
        .await;
        want(&db, second, &events).await;
        match goes {
            Dropped => set_state(&db, first, "dormant").await,
            Paused => own.nets[0].closed(0, "rate-limited: slow down"),
            Closed => {
                role.until("a body of the first relay", || async {
                    !seen(&db, first, "req").await.is_empty()
                })
                .await;
                own.nets[0].kill(0).await;
            }
            Late => {}
            Stopped => {
                let steps = role.steps();
                role.stop().await;
                none_lost(&db, first, &events).await;
                set_state(&db, first, "dormant").await;
                role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring(steps)).await;
            }
        }
        role.until(&format!("no row, {goes:?}"), || async {
            wanted_rows(&db, first).await + wanted_rows(&db, second).await == 0
        })
        .await;
        let by_first = seen(&db, first, "req").await;
        let answers = matches!(goes, Closed | Late);
        assert_eq!(by_first.is_empty(), !answers, "{goes:?}");
        for relay in [first, second] {
            assert_eq!(sighted(&db, relay).await, hex_ids(&events), "{goes:?}");
        }
        role.stop().await;
    }
}

/// The failed probes and body requests that the runner logged: the plan step of each, and its number in its run.
pub(super) fn unreached(role: &Role) -> Vec<(u64, u64)> {
    let lines = room::lines(role, "relay not reached");
    lines
        .iter()
        .map(|(step, f)| (*step, f["failures"]))
        .collect()
}

// Property: the sweep dials a relay that is down by the failure ladder, not at each step of the plan, with a live socket
// and with none (`revisit`): the row that only this relay announced stays, and a dial that reached nothing is given back,
// so no budget ends such dials. Source of truth: docs/spec/collect.md#history-reach; the waits of #backoff by hand, with a
// step of 601 s: in the first hour, steps 1 to 6, each is over at the next step, then each takes 1 h less a fifth or more,
// 5 steps, so of 20 steps at most 1 to 7, 12 and 17 have a dial.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_is_down_is_dialled_by_its_ladder() {
    for live in [1, 0] {
        let db = TempDb::new().await;
        let mut own = Own::default();
        let down = own.add(&db, &[], ReplayClass::Paged, None).await;
        own.nets[0].kill(0).await;
        want_made_up(&db, down, 1).await;
        let wiring = Wiring {
            sockets: Sockets { live, history: 2 },
            discovered: true,
            ..Wiring::default()
        };
        let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
        let steps = Arc::clone(&role.steps);
        role.until("20 steps with the relay down", || async {
            steps.load(Ordering::SeqCst) > 20
        })
        .await;
        let failed = unreached(&role);
        let dials = failed.iter().filter(|(step, _)| *step <= 20).count();
        assert!((3..=9).contains(&dials), "{live} live places: {failed:?}");
        assert_eq!(wanted_rows(&db, down).await, 1);
        role.stop().await;
    }
}

// Property: the rows of a relay that is down go to the other relay that announced the same ids, with a live socket and
// with none (`revisit`). Its run of failures ends when it answers a session, not only a request of bodies: the next
// failure is the first of a run. Source of truth: docs/spec/collect.md#history-reach; the failures that the runner
// logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_leave_a_relay_that_is_down() {
    let events = synthetic(600);
    for live in [2, 0] {
        let db = TempDb::new().await;
        let mut own = Own::default();
        let first = own.add(&db, &[], ReplayClass::Paged, None).await;
        let second = own.add(&db, &events, ReplayClass::Paged, None).await;
        own.nets[0].kill(0).await;
        for relay in [first, second] {
            want(&db, relay, &events).await;
        }
        let wiring = Wiring {
            sockets: Sockets { live, history: 2 },
            discovered: true,
            ..Wiring::default()
        };
        let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
        let steps = Arc::clone(&role.steps);
        role.until("20 steps with the relay down", || async {
            steps.load(Ordering::SeqCst) >= 20
        })
        .await;
        let rows = wanted_rows(&db, first).await + wanted_rows(&db, second).await;
        assert_eq!(rows, 0, "{live} live places");
        for relay in [first, second] {
            assert_eq!(sighted(&db, relay).await, hex_ids(&events));
        }
        let dead = unreached(&role).len();
        assert!(dead > 0, "{live} live places");

        own.nets[0].restart(0).await.unwrap();
        asks::write_class(&db, first, Class::Paged).await;
        let actors = Arc::clone(&role.actors);
        role.until("an answer of the relay that is back", || async {
            read_actors(&actors)[&first].status().failed_run == 0
        })
        .await;
        let from = role.steps();
        role.until("two steps more", || async {
            steps.load(Ordering::SeqCst) >= from + 2
        })
        .await;
        own.nets[0].kill(0).await;
        want_made_up(&db, first, 1).await;
        let tapped = Arc::clone(&role.tapped);
        role.until("the relay down again", || async {
            room::told(&tapped, "relay not reached").len() > dead
        })
        .await;
        assert_eq!(unreached(&role)[dead].1, 1, "{live} live places");
        role.stop().await;
    }
}

// Property: 16 requests to relays that write one event in 5 s, as many as the connections of the fetch and the turns of
// the sweep, hold both until they are late: then one more relay is served, in the same step, while those 16 are still
// open. No row of the 16 is lost and none counts an attempt. Source of truth: `wanted`, `sightings` and the requests
// that the relays count; docs/spec/collect.md#slow-request; the plan's clock, which only the test moves: 601 s a step.
// Hostile: a relay that is never silent, so no silence ends its request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_requests_free_the_fetch() {
    const EACH: usize = 600;
    let db = TempDb::new().await;
    let corpus = synthetic((FETCH_SLOTS + 1) * EACH);
    let chunks: Vec<&[Event]> = corpus.chunks(EACH).collect();
    let mut own = Own::default();
    for (i, events) in chunks.iter().enumerate() {
        let hostile = (i < FETCH_SLOTS).then_some(TRICKLE);
        let relay = own.add(&db, events, ReplayClass::Paged, hostile).await;
        want(&db, relay, events).await;
    }
    let wiring = Wiring {
        slow: SLOW,
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    role.until("a request at each slow relay", || async {
        (0..FETCH_SLOTS).all(|i| own.asked(i).len() == 1)
    })
    .await;
    let relays: Vec<RelayId> = own.relays.iter().map(|(r, _)| *r).collect();
    let (last, slow) = (relays[FETCH_SLOTS], &relays[..FETCH_SLOTS]);
    // This step finds the requests open: their time starts.
    role.step_with_bytes(slow).await;
    assert_eq!(wanted_rows(&db, last).await, 600);
    assert!(own.asked(FETCH_SLOTS).is_empty());
    role.step_with_bytes(slow).await;
    role.until("no row of the last relay", || async {
        wanted_rows(&db, last).await == 0
    })
    .await;
    assert_eq!(role.steps(), 3);
    assert_eq!(seen(&db, last, "req").await, hex_ids(chunks[FETCH_SLOTS]));
    for (i, events) in chunks[..FETCH_SLOTS].iter().enumerate() {
        assert_eq!(own.asked(i).len(), 1, "a late relay gets no second request");
        none_lost(&db, own.relays[i].0, events).await;
    }
    role.stop().await;
}

// Property: the waits that collect itself makes for a request make it late never: 40 healthy relays have the same 500
// events and a row for each, a credit of 1 byte gives no permit for five steps of the plan, 601 s each, and once there
// is credit each id is asked once, in at most 16 requests. Else each step gives the ids to the next holders, and the
// requests that wait go out too. Source of truth: the requests that the relays count and `wanted`;
// docs/spec/collect.md#slow-request. Restricted: more holders than the connections of the fetch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_of_collect_makes_no_request_late() {
    const HOLDERS: usize = 40;
    let events = synthetic(500);
    let db = TempDb::new().await;
    let mut own = Own::default();
    for _ in 0..HOLDERS {
        let relay = own.add(&db, &events, ReplayClass::Paged, None).await;
        want(&db, relay, &events).await;
    }
    let wiring = Wiring {
        slow: SLOW,
        credit: 1,
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    for _ in 0..5 {
        role.step().await;
    }
    assert!((0..HOLDERS).all(|i| own.asked(i).is_empty()));
    role.credit.set(CREDIT);
    role.until("no row", || async {
        let rows = "SELECT count(*) FROM wanted WHERE relay >= $1";
        pg_count(&db, rows, RelayId(0)).await == 0
    })
    .await;
    let asked: Vec<BTreeSet<EventId>> = (0..HOLDERS).flat_map(|i| own.asked(i)).collect();
    assert!(asked.len() <= FETCH_SLOTS, "{} requests", asked.len());
    let ids: Vec<EventId> = asked.into_iter().flatten().collect();
    assert_eq!(ids.len(), 500, "an id asked twice");
    for (relay, _) in &own.relays {
        assert_eq!(sighted(&db, *relay).await, hex_ids(&events));
    }
    role.stop().await;
}

// Property: late requests keep to the half of the history pool that the sweep may take, so slow relays leave the other
// half to history: of four relays that write one event in 5 s, with 600 rows each, two hold a place of the four, and a
// NIP-77 relay that comes later covers its window, with ids that a late request has too. A session that the plan gives
// one of the two behind its open request frees no turn, and one whose request is late gets no session, which would wait
// behind that request. Source of truth: the requests that the relays count, `sessions FINAL` and the runner's line for
// each session that starts; docs/spec/collect.md#slow-request. Restricted: a pool of 4, so of the two late requests one
// is past a quarter of it. Hostile: relays that are never silent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_relays_leave_half_of_the_pool() {
    const SLOW_RELAYS: usize = 4;
    let db = TempDb::new().await;
    let corpus = synthetic(SLOW_RELAYS * 600);
    let mut own = Own::default();
    for events in corpus.chunks(600) {
        let relay = own
            .add(&db, events, ReplayClass::Paged, Some(TRICKLE))
            .await;
        want(&db, relay, events).await;
    }
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let window = [&corpus[..50], &corpus[600..650], &synthetic(100)[..]].concat();
    let good = own.add(&db, &window, nip77, None).await;
    asks::write_class(&db, good, Class::Nip77).await;
    set_state(&db, good, "dormant").await;
    let wiring = Wiring {
        slow: SLOW,
        discovered: true,
        sockets: Sockets {
            live: 1_000,
            history: 4,
        },
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    let asked = || -> Vec<RelayId> {
        let slow = own.relays[..SLOW_RELAYS].iter().enumerate();
        let slow = slow.filter(|(i, _)| !own.asked(*i).is_empty());
        slow.map(|(_, (relay, _))| *relay).collect()
    };
    role.until("two slow relays asked", || async { asked().len() == 2 })
        .await;
    let two = asked();
    asks::write_class(&db, two[0], Class::Paged).await;
    for _ in 0..3 {
        role.step_with_bytes(&two).await;
    }
    asks::write_class(&db, two[1], Class::Paged).await;
    set_state(&db, good, "active").await;
    while november_neg(&db, good).await.is_none() {
        assert!(role.steps() < 100, "no session of the relay that serves");
        role.step_with_bytes(&two).await;
    }
    assert_eq!(november_neg(&db, good).await.unwrap().0, "ok");
    assert_eq!(asked(), two, "a third slow relay holds a place");
    let starts: BTreeSet<u64> = {
        let tapped = role.tapped.lock().unwrap();
        let starts = tapped
            .log
            .iter()
            .filter(|l| l.1 == "history session starts");
        starts.map(|(_, _, fields)| fields["relay_id"]).collect()
    };
    let expected = [two[0], good].map(|relay| u64::from(relay.0));
    assert_eq!(starts, BTreeSet::from(expected));
    role.stop().await;
}

// Property: the rows that wait for the end of a walk of their relay go out at that end, with no step of the plan between,
// also when the walk took longer than a turn of the sweep: a credit of 1 byte holds the walk for four steps of 300 s,
// and a turn is 900 s. Source of truth: the requests that the relay counts, and the steps of the plan;
// docs/spec/collect.md#slow-request and #sweep-turns. Restricted: the next pass of the sweep comes a step after the end
// of the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_go_out_at_the_end_of_a_walk() {
    let db = TempDb::new().await;
    let below = synthetic_at(20, NOV_1 - 86_400);
    let corpus = [&synthetic(20)[..], &below[..]].concat();
    let mut own = Own::default();
    let relay = own.add(&db, &corpus, ReplayClass::Paged, None).await;
    asks::write_class(&db, relay, Class::Paged).await;
    want(&db, relay, &below).await;
    let wiring = Wiring {
        step_s: 300,
        visit: Duration::from_secs(900),
        credit: 1,
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    // The first step is the runner's own. `step` would take one that did not begin yet for its own, and wake none.
    let steps = Arc::clone(&role.steps);
    role.until("the first step", || async {
        steps.load(Ordering::SeqCst) == 1
    })
    .await;
    for _ in 0..3 {
        role.step_and_epoch().await;
    }
    assert!(own.asked(0).is_empty(), "a request behind the walk");
    role.credit.set(CREDIT);
    role.until("no row", || async { wanted_rows(&db, relay).await == 0 })
        .await;
    assert_eq!(role.steps(), 4);
    assert_eq!(own.asked(0).len(), 1);
    role.stop().await;
}

// Property: a request whose dial waits for a connection is late at once: the ids that a relay is asked while its
// request waits for a permit, and whose last connection another role takes meanwhile, come from the other
// relay that announced them, each asked once, and the first one is never dialled for them. Source of truth: `wanted`,
// `sightings` and the requests that the relays count; docs/spec/collect.md#slow-request and #history-reach. Restricted:
// a credit of 1 byte, which gives no permit. Race: the connection goes between the request and its dial.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_whose_dial_waits_is_late() {
    let events = synthetic(50);
    let db = TempDb::new().await;
    let mut own = Own::default();
    let mut both = Vec::new();
    for _ in 0..2 {
        both.push(own.add(&db, &events, ReplayClass::Paged, None).await);
    }
    // The sweep gives each relay a half of the ids.
    for relay in &both {
        want(&db, *relay, &events).await;
    }
    let wiring = Wiring {
        credit: 1,
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    role.step().await;
    let (table, url) = (role.table.clone(), own.relays[0].1.clone());
    let spend = || {
        // All are back in an hour: none is left now.
        table.told(&url, now_ms() + 3_600_000, 0);
    };
    spend();
    role.step().await;
    role.credit.set(CREDIT);
    role.until("no row", || async {
        spend();
        wanted_rows(&db, both[0]).await + wanted_rows(&db, both[1]).await == 0
    })
    .await;
    assert!(own.asked(0).is_empty());
    let asked: Vec<EventId> = own.asked(1).into_iter().flatten().collect();
    assert_eq!(asked.len(), events.len());
    for relay in both {
        assert_eq!(sighted(&db, relay).await, hex_ids(&events));
    }
    role.stop().await;
}

// Property: a NIP-77 session whose body request waits for a permit over steps of the plan ends `no_credit` when the
// credit goes to 0, as its relay failed nothing. Source of truth: `sessions FINAL`; docs/spec/collect.md#scheduler,
// "Budget". Restricted: a credit of 1 byte, which gives the request no permit and does not stop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_waits_ends_no_credit() {
    let events = synthetic(300);
    let db = TempDb::new().await;
    let mut own = Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let relay = own.add(&db, &events, nip77, None).await;
    asks::write_class(&db, relay, Class::Nip77).await;
    let wiring = Wiring {
        slow: SLOW,
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    role.hold_neg_end.send_replace(true);
    while wanted_rows(&db, relay).await < 300 {
        assert!(role.steps() < 100, "no session of the window");
        role.step_and_epoch().await;
    }
    role.credit.set(1);
    role.release(relay);
    for _ in 0..5 {
        role.step_and_epoch().await;
    }
    let ends = || async {
        let rows = "SELECT toString(status) FROM sessions FINAL WHERE relay = ? AND method = 'neg' AND status != 'open' \
                    ORDER BY ended";
        let rows = db.clickhouse().query(rows).bind(relay.0);
        rows.fetch_all::<String>().await.unwrap()
    };
    let before = ends().await.len();
    assert!(own.asked(0).is_empty());
    role.credit.set(0);
    role.until("the final row", || async { ends().await.len() > before })
        .await;
    assert_eq!(ends().await[before..], ["no_credit"]);
    none_lost(&db, relay, &events).await;
    role.stop().await;
}

// Property: the rows that a relay with another class has from before the start count against the part of each NIP-77
// relay: with 4,900 rows of 5,000 taken, a relay that announces 1,000 ids starts no session and `neg` stays; when those
// rows are gone, it starts. Source of truth: the sessions that the actors open, by the step of the plan, and each `neg`
// of the governor; docs/spec/flow.md#wanted-share (a session starts while the others leave a tenth). Hostile: the
// other relay serves none of its ids.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_from_before_a_start_count() {
    let db = TempDb::new().await;
    let mut own = Own::default();
    let paged = own
        .add(&db, &[], ReplayClass::Paged, Some(Hostile::NoEose))
        .await;
    want_made_up(&db, paged, 4_900).await;
    let ids = Hostile::Advertise {
        ids: 1_000,
        serve: false,
    };
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let relay = own.add(&db, &[], nip77, Some(ids)).await;
    asks::write_class(&db, relay, Class::Nip77).await;
    let wiring = Wiring {
        hold_from: vec![(relay, Trigger::Fetched)],
        wanted_max: Some(5_000),
        wanted: WantedRows {
            total: 5_000,
            per_relay: 1_000,
        },
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    for _ in 0..4 {
        role.step_and_epoch().await;
    }
    let full = role.steps();
    db.postgres()
        .execute(
            "DELETE FROM wanted WHERE relay = $1",
            &[&i32::try_from(paged.0).unwrap()],
        )
        .await
        .unwrap();
    while wanted_rows(&db, relay).await < 1_000 {
        assert!(role.steps() < 100, "no session once there is room");
        role.step_and_epoch().await;
    }
    {
        let tapped = tapped.lock().unwrap();
        assert!(
            tapped.opened.iter().all(|(_, step)| *step > full),
            "{:?}",
            tapped.opened
        );
        let holds = |(n, _): &(governor::Neg, u64)| *n != governor::Neg::MayStart;
        assert!(!tapped.neg.iter().any(holds), "{:?}", tapped.neg);
    }
    role.stop().await;
}

// Property: at the end of its turn a relay with more rows than its room leaves the rows that no request carries, so the
// next relay gets its turn while the request of the first one is still open. Source of truth: the requests that the
// relays count, `wanted` and `sightings`; docs/spec/collect.md#sweep-turns; the plan's clock, 601 s a step and a turn
// of 900 s. Restricted: one turn at a time. Hostile: the first relay writes one event in 5 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_ends_with_open_rows() {
    let db = TempDb::new().await;
    let corpus = synthetic(3_050);
    let (many, few) = corpus.split_at(3_000);
    let mut own = Own::default();
    let first = own.add(&db, many, ReplayClass::Paged, Some(TRICKLE)).await;
    let second = own.add(&db, few, ReplayClass::Paged, None).await;
    want(&db, first, many).await;
    let wiring = Wiring {
        visit: Duration::from_secs(900),
        sockets: ONE_TURN,
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, wiring).await;
    role.until("the request of the first relay", || async {
        !own.asked(0).is_empty()
    })
    .await;
    want(&db, second, few).await;
    role.step().await;
    assert!(own.asked(1).is_empty(), "the turn is of the first relay");
    role.step().await;
    role.until("no row of the second relay", || async {
        wanted_rows(&db, second).await == 0
    })
    .await;
    assert_eq!((role.steps(), own.asked(0).len()), (3, 1));
    assert_eq!(seen(&db, second, "req").await, hex_ids(few));
    none_lost(&db, first, many).await;
    role.stop().await;
}

// Property: a row whose relay has an acknowledged sighting of the id leaves `wanted` with no request, and so does the
// row of another relay, which gets its `neg` sighting; while that sighting is not acknowledged both rows stay. The
// first relay sends the event live. Source of truth: `wanted`, `sightings` and the requests that the relays count,
// which name the id of a second event only: the sweep did read the page; docs/spec/collect.md#sweep. Race: the sweep
// reads the rows while the epoch of the live copy waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_known_body_takes_its_rows_with_no_request() {
    let db = TempDb::new().await;
    let live = synthetic_at(1, DEC_1).remove(0);
    let other = synthetic(1).remove(0);
    let mut own = Own::default();
    let corpus = std::slice::from_ref(&other);
    let a = own.add(&db, corpus, ReplayClass::Paged, None).await;
    let b = own.add(&db, corpus, ReplayClass::Paged, None).await;
    let mut role = Role::start_with(&db, &own.relays, NO_HISTORY, Wiring::default()).await;
    role.until("the live subscription", || async {
        own.nets[0].live_subscriptions(0) == 1
    })
    .await;
    role.hold_chain.send_replace(true);
    own.nets[0].publish(0, live.clone());
    let map = role.map.clone();
    role.until("the live copy in the stage", || async {
        admit::read_map(&map).known_id(&live.id).is_some()
    })
    .await;
    want(&db, a, std::slice::from_ref(&live)).await;
    want(&db, b, &[live.clone(), other.clone()]).await;
    role.until("the other event asked", || async {
        !own.asked(1).is_empty()
    })
    .await;
    role.steps_on().await;
    let rows = (wanted_rows(&db, a).await, wanted_rows(&db, b).await);
    assert_eq!(rows, (1, 2), "no sighting is acknowledged");
    role.hold_chain.send_replace(false);
    role.until("no row", || async {
        wanted_rows(&db, a).await + wanted_rows(&db, b).await == 0
    })
    .await;
    let at = sightings_of(&db, &live.id).await;
    assert!(at.contains(&(a.0, "live".to_owned())), "{at:?}");
    assert!(at.contains(&(b.0, "neg".to_owned())), "{at:?}");
    for i in [0, 1] {
        assert!(!own.asked(i).iter().flatten().any(|id| *id == live.id));
    }
    role.stop().await;
}

// Property: the ids that wait in the long queue of a relay with a NIP-77 session go to another relay that announced
// them too, so a session that takes hours does not hold them out of the sweep. The tap holds the end of the session's
// first request, so its relay is asked for nothing more; of the 4,000 rows of each relay at most the 500 of that
// request and the 2,000 of a queue that is not long stay, and the session is open then. Source of truth: `wanted`,
// `sightings` and `sessions FINAL`; docs/spec/collect.md#sweep. Race: the sweep takes the ids while the session waits
// on them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ids_of_a_busy_relay_go_by_another() {
    let events = synthetic(4_000);
    let db = TempDb::new().await;
    let mut own = Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let busy = own.add(&db, &events, nip77, None).await;
    let other = own.add(&db, &events, ReplayClass::Paged, None).await;
    let wiring = Wiring {
        hold_from: vec![(busy, Trigger::Fetched)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the session's first request held", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    want(&db, other, &events).await;
    role.until("the queue of the session short", || async {
        wanted_rows(&db, busy).await <= 2_500
    })
    .await;
    assert!(november_neg(&db, busy).await.is_none());
    assert!(seen(&db, busy, "neg").await.len() >= 1_000);
    assert!(seen(&db, other, "req").await.len() >= 1_000);
    none_lost(&db, busy, &events).await;
    none_lost(&db, other, &events).await;
    role.stop().await;
}

// Property: while a NIP-77 session compares its window, the sweep asks no other relay for the ids that it named, as the
// samples of the session judge its claims before its relay gets a sighting; once it is through, the rows of both relays
// go. Source of truth: the requests that the relays count: the other relay is asked for a second event only, so the
// sweep did read the page; `wanted` and `sightings`; docs/spec/collect.md#sweep. Race: the sweep reads the rows while the
// tap holds the end of the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ids_of_a_session_that_compares_wait() {
    let db = TempDb::new().await;
    let events = synthetic(300);
    let below = synthetic_at(1, NOV_1 - 86_400);
    let mut own = Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let compares = own.add(&db, &events, nip77, None).await;
    let all = [&events[..], &below[..]].concat();
    let other = own.add(&db, &all, ReplayClass::Paged, None).await;
    let mut role = Role::start(&db, &own.relays, NOV_1).await;
    role.hold_neg_end.send_replace(true);
    role.until("the rows of the session", || async {
        wanted_rows(&db, compares).await == 300
    })
    .await;
    want(&db, other, &all).await;
    role.until("the event that no session named", || async {
        wanted_rows(&db, other).await == 300
    })
    .await;
    assert_eq!(own.asked(1), [BTreeSet::from([below[0].id])]);
    role.release(compares);
    role.until("no row", || async {
        wanted_rows(&db, compares).await + wanted_rows(&db, other).await == 0
    })
    .await;
    assert_eq!(sighted(&db, compares).await, hex_ids(&events));
    assert_eq!(sighted(&db, other).await, hex_ids(&all));
    role.stop().await;
}

// Property: the ids that a NIP-77 session waits for at a holder in a session go to another holder as soon as that one is
// free, before the plan gives it its next session. Both holders are in a walk of 2023-12 when the relay of the session
// serves none of its 10 ids; the walk of the second ends, and the second is asked for them while the first still walks.
// Source of truth: docs/spec/collect.md#slow-request ("It goes out when a holder that was not asked is free again") and
// the requests that the relays count. Hostile: the relay announces ids that it does not serve. Race: the ids wait for
// the first holder when the second comes back; its next walk would bring the bodies with no request by id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_ids_go_to_the_holder_that_is_back() {
    let named = synthetic(10);
    let newest = synthetic_at(1, DEC_1 + 86_400);
    let corpus = [&named[..], &newest[..]].concat();
    let db = TempDb::new().await;
    let mut own = Own::default();
    let first = own.add(&db, &corpus, ReplayClass::Paged, None).await;
    let second = own.add(&db, &corpus, ReplayClass::Paged, None).await;
    for holder in [first, second] {
        asks::write_class(&db, holder, Class::Paged).await;
    }
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let relay = own
        .add(&db, &named, nip77, Some(Hostile::AdvertisePopular))
        .await;
    let wiring = Wiring {
        hold_from: [first, second]
            .map(|r| (r, Trigger::Copy(newest[0].id)))
            .to_vec(),
        // No revisit comes due: the end of another session of the relay gives its ids a holder again too.
        step_s: 1,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until(
        "both walks and the end of the reconciliation held",
        || async {
            let walks = {
                let tapped = tapped.lock().unwrap();
                let held = |r| tapped.held_from.iter().any(|(of, _)| *of == r);
                held(first) && held(second) && tapped.held.len() == 1
            };
            walks && wanted_rows(&db, relay).await == 10
        },
    )
    .await;
    for holder in [first, second] {
        want(&db, holder, &named).await;
    }
    role.release(relay);
    role.until("the relay was asked for its own ids", || async {
        !own.asked(2).is_empty()
    })
    .await;
    role.steps_on().await;
    assert!(own.asked(0).is_empty() && own.asked(1).is_empty());
    role.release(second);
    role.until("no row of the second holder", || async {
        wanted_rows(&db, second).await == 0
    })
    .await;
    let ids: BTreeSet<EventId> = named.iter().map(|e| e.id).collect();
    assert_eq!(own.asked(1), [ids]);
    assert!(own.asked(0).is_empty());
    role.release(first);
    role.stop().await;
}

// Property: the last ids of a NIP-77 session that wait for a request to another relay do not hold the session: once
// that request is late its own relay is asked, and the session ends `ok` while the request is still open. On staging
// four sessions waited an hour so, with all but a few of up to 227,000 bodies there (issue #2555). Source of truth:
// `sessions FINAL`, `sightings` and the requests that the relays count; docs/spec/collect.md#slow-request. Hostile: the
// other relay writes one event in 5 s. Race: it is asked for the ids, by the sweep, before the session names them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_does_not_wait_for_a_late_relay() {
    let events = synthetic(300);
    let db = TempDb::new().await;
    let mut own = Own::default();
    let nip77 = ReplayClass::Nip77(Nip77::default());
    let slow = own
        .add(&db, &events, ReplayClass::Paged, Some(TRICKLE))
        .await;
    let relay = own.add(&db, &events, nip77, None).await;
    set_state(&db, relay, "dormant").await;
    want(&db, slow, &events).await;
    let wiring = Wiring {
        slow: SLOW,
        discovered: true,
        ..by_step()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    role.until("the request of the slow relay", || async {
        !own.asked(0).is_empty()
    })
    .await;
    set_state(&db, relay, "active").await;
    while november_neg(&db, relay).await.is_none() {
        assert!(role.steps() < 100, "the session waits");
        role.step_and_epoch().await;
    }
    let (status, found, missing, _) = november_neg(&db, relay).await.unwrap();
    assert_eq!((status.as_str(), missing), ("ok", 0), "found {found}");
    assert_eq!(own.asked(0).len(), 1);
    assert_eq!(sighted(&db, relay).await, hex_ids(&events));
    role.stop().await;
}

// Property: relays at their cap of `wanted` do not hold the NIP-77 sessions of a relay that has room: with five relays
// that announce ids which they do not serve, as many as the cap of each, a sixth starts its session and covers its window, and
// `neg` is never on hold. With a fifth of the total for each, five relays took all of it. Source of truth: `wanted`,
// `sessions FINAL` and each `neg` of the governor; docs/spec/flow.md#wanted-share, the caps worked out by hand: 1,000
// of 5,000 rows for a relay alone, and 327 for the sixth. Hostile: the five relays announce ids that nobody has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relays_at_their_cap_leave_room_for_another() {
    const CAPS: [i64; 5] = [1_000, 800, 640, 512, 409];
    let db = TempDb::new().await;
    let mut own = Own::default();
    let nip77 = || ReplayClass::Nip77(Nip77::default());
    let mut full = Vec::new();
    for cap in CAPS {
        let ids = Hostile::Advertise {
            ids: usize::try_from(cap).unwrap(),
            serve: false,
        };
        full.push(own.add(&db, &[], nip77(), Some(ids)).await);
    }
    let events = synthetic(200);
    let sixth = own.add(&db, &events, nip77(), None).await;
    for (relay, _) in &own.relays[1..] {
        set_state(&db, *relay, "dormant").await;
    }
    let wiring = Wiring {
        // No attempt is counted, so the rows of the five stay.
        hold_from: full.iter().map(|r| (*r, Trigger::Fetched)).collect(),
        discovered: true,
        wanted_max: Some(5_000),
        wanted: WantedRows {
            total: 5_000,
            per_relay: 1_000,
        },
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &own.relays, NOV_1, wiring).await;
    for (relay, cap) in full.iter().zip(CAPS) {
        set_state(&db, *relay, "active").await;
        role.until(&format!("{cap} rows of {relay:?}"), || async {
            wanted_rows(&db, *relay).await == cap
        })
        .await;
    }
    set_state(&db, sixth, "active").await;
    role.until("the final row of the sixth relay", || async {
        november_neg(&db, sixth).await.is_some()
    })
    .await;
    let row = november_neg(&db, sixth).await.unwrap();
    assert_eq!((row.0.as_str(), row.1, row.2), ("ok", 200, 0));
    let neg = role.tapped.lock().unwrap().neg.clone();
    assert!(
        neg.iter().all(|(n, _)| *n == governor::Neg::MayStart),
        "{neg:?}"
    );
    role.stop().await;
}
