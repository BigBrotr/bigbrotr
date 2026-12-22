//! The windows of history against the memory that the dedupe map has left (docs/spec/collect.md#dedupe-map, "Window
//! load"): a month that does not fit opens in pieces, one that fits opens whole, and a second that never fits stops
//! only the relays that need it. The ids that fill the map are the sightings of a relay that the role does not know.
//! The windows are read from the log of the runner, the sessions from the record with the SQL of this file.

use bigbrotr_core::Class;
use bigbrotr_replay::fixtures;

use super::asks::{covered_from, steps_on, write_class};
use super::*;

const DAY: u64 = 86_400;
/// What an id of a loaded window takes: 64 B in the map and 48 B in the list (docs/spec/collect.md#dedupe-map).
const ID: u64 = 112;
/// What an id of a day takes in the two reads that the sessions of a window can run beside it: 48 B in each list.
const READ: u64 = 96;
/// The events of one day of `november`.
const A_DAY: u64 = 20;

fn event(created_at: u64, n: u64) -> Event {
    let keys = fixtures::keys();
    let content = format!("{created_at} {n}");
    fixtures::signed(&keys[0], created_at, Kind(1), Vec::new(), content)
}

/// `A_DAY` events in each day of 2023-11, the first in its first second and the last in its last.
fn november() -> Vec<Event> {
    (NOV_1..DEC_1)
        .step_by(usize::try_from(DAY).unwrap())
        .flat_map(|day| (0..A_DAY).map(move |n| event(day + n * (DAY - 1) / (A_DAY - 1), n)))
        .collect()
}

/// Writes a sighting of each event on a relay that the role does not know.
async fn stored_elsewhere(db: &TempDb, events: &[Event]) {
    let url = canonical("wss://elsewhere.replay.test").unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let copies: Vec<(&Event, RelayId)> = events.iter().map(|e| (e, relay)).collect();
    sightings_by_writer(db, &copies).await;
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

/// The windows of history that the runner opened and closed so far, in order: `(opened, t_from, t_to)`.
fn windows(role: &Role) -> Vec<(bool, u64, u64)> {
    let tapped = role.tapped.lock().unwrap();
    let of = |(what, f): &(String, BTreeMap<&str, u64>)| match what.as_str() {
        "history window opens" => Some((true, f["t_from"], f["t_to"])),
        "history window closes" => Some((false, f["t_from"], f["t_to"])),
        _ => None,
    };
    tapped.log.iter().filter_map(of).collect()
}

/// The most bytes that the windows of `log` held at one time, for the ids of `events`, with two reads of the fullest
/// day of them.
fn most_held(log: &[(bool, u64, u64)], events: &[Event]) -> u64 {
    let ids = |from: u64, to: u64| {
        let ids = events.iter().filter(|e| (from..to).contains(&e.created_at));
        u64::try_from(ids.count()).unwrap()
    };
    let mut open: Vec<(u64, u64)> = Vec::new();
    let mut most = 0;
    for &(opened, from, to) in log {
        if opened {
            open.push((from, to));
        } else {
            open.retain(|w| *w != (from, to));
        }
        let load: u64 = open.iter().map(|&(from, to)| ids(from, to) * ID).sum();
        let days = open.iter().flat_map(|&(from, to)| {
            (from / DAY..to.div_ceil(DAY))
                .map(move |day| (from.max(day * DAY), to.min((day + 1) * DAY)))
        });
        let day = days.map(|(from, to)| ids(from, to)).max().unwrap_or(0);
        most = most.max(load + day * READ);
    }
    most
}

/// Runs history over 2023-11 on two relays with `left` bytes for the open windows, until each relay has a closed
/// session over every second of the month and a sighting of each event. Returns the log of the windows, the written
/// windows of the sessions of each relay in the month, and the events.
async fn walk_november(left: u64) -> (Vec<(bool, u64, u64)>, Vec<Vec<(u64, u64)>>, Vec<Event>) {
    let db = TempDb::new().await;
    let events = november();
    stored_elsewhere(&db, &events).await;
    let (_net, relays) = two_relays(&db, &events).await;
    let wiring = Wiring {
        room: Room {
            // The ids of a closed window that the stage saw stay 48 h in the map, as arrivals.
            arrival: u64::try_from(events.len()).unwrap() * 64,
            windows: left,
        },
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.until("a session over each second of the month", || async {
        let written = written(&db).await;
        relays.iter().all(|(r, _)| {
            written
                .get(&r.0)
                .is_some_and(|ws| holds(ws, NOV_1, START_S))
        })
    })
    .await;
    let ids = hex_ids(&events);
    role.until("a sighting of each event on each relay", || async {
        let mut all = true;
        for (r, _) in &relays {
            all &= sighted(&db, *r).await == ids;
        }
        all
    })
    .await;
    let log = windows(&role);
    role.stop().await;
    let written = written(&db).await;
    let sessions = relays
        .iter()
        .map(|(r, _)| {
            let ws = written[&r.0].iter().filter(|(from, _)| *from < DEC_1);
            ws.copied().collect()
        })
        .collect();
    (log, sessions, events)
}

// scheduler::windows_fit_the_map. Property: with less memory left than the load of a month, the plan opens the month
// in smaller windows, never holds more than that memory with a read of a session start and one of a spot check beside
// them, and the sessions of a paged and of a NIP-77 relay still cover the whole month, each second once. Race: windows
// close and open while sessions of the other relay run. Sources of truth: docs/spec/collect.md#dedupe-map (64 B and
// 48 B an id; a window that does not fit is split), the seconds of the events of the test, `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_fit_the_map() {
    let left = 20_000;
    let (log, sessions, events) = walk_november(left).await;
    let month = u64::try_from(events.len()).unwrap() * ID;
    assert!(month > 3 * left);
    assert!(most_held(&log, &events) <= left, "{log:?}");
    assert!(most_held(&log, &events) > 0, "{log:?}");
    let opened: Vec<_> = log.iter().filter(|(o, ..)| *o).collect();
    for ws in &sessions {
        assert!(ws.len() >= 4, "{ws:?}");
        for pair in ws.windows(2) {
            assert_eq!(pair[0].1, pair[1].0, "{ws:?}");
        }
        for (from, to) in ws {
            assert!(
                opened.iter().any(|(_, f, t)| f <= from && to <= t),
                "the session {from}..{to} is in no window of {opened:?}"
            );
        }
    }
}

// scheduler::whole_month_when_it_fits. Property: with memory left for the load of a month and the two reads of a day
// beside it, the plan opens the month in one window, and each relay covers it with one session; with room for the
// month but not for the reads, it opens more than one. Sources of truth: as `windows_fit_the_map`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whole_month_when_it_fits() {
    let month = u64::try_from(november().len()).unwrap() * ID;
    // A day more than the reads take: the runner takes the ids of one of its counts as evenly spread.
    let reads = (A_DAY + 1) * READ;
    let (fits, less) = tokio::join!(walk_november(month + reads), walk_november(month));
    let of_november = |log: &[(bool, u64, u64)]| -> Vec<(u64, u64)> {
        let opened = log.iter().filter(|(o, from, _)| *o && *from < DEC_1);
        opened.map(|&(_, from, to)| (from, to)).collect()
    };
    assert_eq!(of_november(&fits.0), [(NOV_1, DEC_1)]);
    assert_eq!(fits.1, [[(NOV_1, DEC_1)], [(NOV_1, DEC_1)]]);
    assert!(of_november(&less.0).len() > 1, "{:?}", less.0);
}

// scheduler::full_second_stops_no_other_relay. Property: hostile: one second of 2023-11 has more ids than the memory
// left. No window ever opens over it, one log line names it, its bytes and the memory, once over the plan steps that
// still find it, and the relay that needs it covers each second above it; a relay that needs only 2023-10 covers it.
// Sources of truth: as `windows_fit_the_map`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_second_stops_no_other_relay() {
    let db = TempDb::new().await;
    let full = NOV_1 + 14 * DAY + 12_345;
    let crowd: Vec<Event> = (0..60).map(|n| event(full, n)).collect();
    stored_elsewhere(&db, &crowd).await;
    let (_net, relays) = two_relays(&db, &[event(OCT_15, 0), event(DEC_1 - 1, 0)]).await;
    let [stopped, other] = [relays[0].0, relays[1].0];
    covered_from(&db, 2, other, NOV_1).await;
    let left = 60 * (ID + READ) - 1;
    let wiring = Wiring {
        room: Room {
            arrival: 60 * 64,
            windows: left,
        },
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, OCT_1, wiring).await;
    role.until("each relay covers what it can", || async {
        let written = written(&db).await;
        let covers = |r: RelayId, from, to| written.get(&r.0).is_some_and(|w| holds(w, from, to));
        covers(stopped, full + 1, START_S) && covers(other, OCT_1, NOV_1)
    })
    .await;
    steps_on(&mut role, 5).await;
    let log = windows(&role);
    assert!(
        log.iter()
            .all(|(_, from, to)| !(*from..*to).contains(&full)),
        "{log:?}"
    );
    let told: Vec<BTreeMap<&str, u64>> = {
        let tapped = role.tapped.lock().unwrap();
        let of_it = tapped.log.iter().filter(|(_, f)| f.contains_key("second"));
        of_it.map(|(_, f)| f.clone()).collect()
    };
    let line = BTreeMap::from([
        ("relay", u64::from(stopped.0)),
        ("second", full),
        ("bytes", 60 * (ID + READ)),
        ("windows", left),
    ]);
    assert_eq!(told, [line]);
    role.stop().await;
    let written = written(&db).await;
    assert!(
        written[&stopped.0].iter().all(|(from, _)| *from > full),
        "{written:?}"
    );
}

// Property: the memory kept free for the reads of sessions is two lists of the densest day, wherever that day starts
// between two counted ranges, clipped to the window; the whole load when the window is shorter than a day; nothing for
// an empty range. Source of truth: docs/spec/collect.md#dedupe-map (a list takes 48 B of the 112 B of an id).
#[test]
fn two_reads_of_the_densest_day() {
    let w = |t_from, t_to| Window { t_from, t_to };
    let two_days = [(w(0, DAY), 10 * ID), (w(DAY, 2 * DAY), 20 * ID)];
    assert_eq!(beside(&two_days, w(0, 2 * DAY)), 20 * READ);
    assert_eq!(beside(&two_days, w(0, DAY)), 10 * READ);
    assert_eq!(beside(&two_days, w(DAY, DAY + DAY / 2)), 10 * READ);
    let across_midnight = [(w(DAY / 2, DAY), 10 * ID), (w(DAY, DAY + DAY / 2), 10 * ID)];
    assert_eq!(beside(&across_midnight, w(0, 3 * DAY)), 20 * READ);
    assert_eq!(beside(&[(w(5, 6), 7 * ID)], w(0, 31 * DAY)), 7 * READ);
    assert_eq!(beside(&[(w(0, DAY), 0)], w(0, DAY)), 0);
    assert_eq!(beside(&[], w(0, DAY)), 0);
}
