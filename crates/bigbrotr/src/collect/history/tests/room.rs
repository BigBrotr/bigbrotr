//! The windows of history against the memory that the dedupe map has left (docs/spec/collect.md#dedupe-map, "Window
//! load"): a month that does not fit opens in pieces, one that fits opens whole, and a second that never fits stops
//! only the relays that need it. The ids that fill the map are the sightings of a relay that the role does not know.
//! The windows are read from the log of the runner, the sessions from the record with the SQL of this file.

use bigbrotr_core::Class;
use bigbrotr_replay::fixtures;

use super::asks::{covered_from, runner_alone, steps_on, write_class};
use super::neg::wanted_rows;
use super::*;

const DAY: u64 = 86_400;
/// 2023-11-16 00:00 UTC: the middle of the month.
const NOV_16: u64 = NOV_1 + 15 * DAY;
/// What an id of a loaded window takes: 64 B in the map and 48 B in the list (docs/spec/collect.md#dedupe-map).
const ID: u64 = 112;
/// What an id of a day takes in the two reads that the sessions of a window can run beside it: 48 B in each list.
const READ: u64 = 96;
/// The events of one day of `november`.
const A_DAY: u64 = 20;
/// Half of `november` with the two reads of a day: a day more than the reads take, as the runner takes the ids of one
/// of its counts as evenly spread.
const HALF: u64 = 15 * A_DAY * ID + (A_DAY + 1) * READ;

fn event(created_at: u64, n: u64) -> Event {
    let keys = fixtures::keys();
    let content = format!("{created_at} {n}");
    fixtures::signed(&keys[0], created_at, Kind(1), Vec::new(), content)
}

/// `A_DAY` events in each day of 2023-11, the first in its first second and the last in its last.
fn november() -> Vec<Event> {
    days(NOV_1, DEC_1)
}

/// `A_DAY` events in each day of `[from, to)`, as `november`.
fn days(from: u64, to: u64) -> Vec<Event> {
    (from..to)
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

/// The log lines `what` of the runner so far, in order: the plan step and the number fields.
fn lines(role: &Role, what: &str) -> Vec<(u64, BTreeMap<&'static str, u64>)> {
    let tapped = role.tapped.lock().unwrap();
    let of_it = tapped.log.iter().filter(|(_, message, _)| message == what);
    of_it.map(|(step, _, f)| (*step, f.clone())).collect()
}

/// The windows of history that the runner opened and closed so far, in order: `(opened, t_from, t_to)`.
fn windows(tapped: &Mutex<Tapped>) -> Vec<(bool, u64, u64)> {
    let tapped = tapped.lock().unwrap();
    let of = |(_, what, f): &(u64, String, BTreeMap<&str, u64>)| match what.as_str() {
        "history window opens" => Some((true, f["t_from"], f["t_to"])),
        "history window closes" => Some((false, f["t_from"], f["t_to"])),
        _ => None,
    };
    tapped.log.iter().filter_map(of).collect()
}

/// The windows that `log` opened in 2023-11, in order.
fn opened_in_november(log: &[(bool, u64, u64)]) -> Vec<(u64, u64)> {
    let opened = log.iter().filter(|(o, from, _)| *o && *from < DEC_1);
    opened.map(|&(_, from, to)| (from, to)).collect()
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

/// Waits until each relay has a closed session over every second of 2023-11 and a sighting of each event, and stops
/// the role. Returns the written windows of the sessions of each relay in the month.
async fn covered_november(
    db: &TempDb,
    mut role: Role,
    relays: &[(RelayId, RelayUrl)],
    events: &[Event],
) -> (Vec<(bool, u64, u64)>, Vec<Vec<(u64, u64)>>) {
    role.until("a session over each second of the month", || async {
        let written = written(db).await;
        relays.iter().all(|(r, _)| {
            written
                .get(&r.0)
                .is_some_and(|ws| holds(ws, NOV_1, START_S))
        })
    })
    .await;
    let ids = hex_ids(events);
    role.until("a sighting of each event on each relay", || async {
        let mut all = true;
        for (r, _) in relays {
            all &= sighted(db, *r).await == ids;
        }
        all
    })
    .await;
    let log = windows(&role.tapped);
    role.stop().await;
    let written = written(db).await;
    let sessions = relays
        .iter()
        .map(|(r, _)| {
            let ws = written[&r.0].iter().filter(|(from, _)| *from < DEC_1);
            ws.copied().collect()
        })
        .collect();
    (log, sessions)
}

/// `runner` with `arrival` bytes for the 48 h part of the map and `windows` for the open windows.
fn bound(runner: &mut Runner, arrival: u64, windows: u64) {
    let room = Room {
        arrival,
        windows,
        ..ROOM
    };
    runner.setup.room = room;
    runner.parts.hub = runner.parts.hub.clone().with_account(Account::new(room));
}

/// The role on `relays` from 2023-11-01 with `windows` bytes for the open windows. The map holds no other id: a copy of
/// a history session holds its id only by the window. The session of the paged relay over 2023-11-30 does not end, and
/// its window stays open, until the test releases the relay.
async fn held_in_november(
    db: &TempDb,
    relays: &[(RelayId, RelayUrl)],
    step_s: u64,
    windows: u64,
) -> Role {
    let wiring = Wiring {
        step_s,
        hold_from: vec![(relays[0].0, Trigger::Check(DEC_1 - DAY))],
        room: Room {
            arrival: 0,
            windows,
            ..ROOM
        },
        ..Wiring::default()
    };
    Role::start_with(db, relays, NOV_1, wiring).await
}

// scheduler::windows_fit_the_map. Property: with memory left for half of a month, the plan opens the month in two
// windows, one after the other. While the first one is open the relay that is done with it waits, with one log line,
// and no window opens beside it; when it closes, the second opens whole at once, in the memory of the ids that the
// first gave back. The sessions of a paged and of a NIP-77 relay cover the whole month, each second once. Race: the
// NIP-77 relay needs the second below the window that the paged relay still holds. Sources of truth:
// docs/spec/collect.md#dedupe-map (64 B and 48 B an id; "The memory left"), the seconds of the events of the test,
// `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_fit_the_map() {
    let db = TempDb::new().await;
    let events = november();
    stored_elsewhere(&db, &events).await;
    let (_net, relays) = two_relays(&db, &events).await;
    let mut role = held_in_november(&db, &relays, STEP_S, HALF).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("a relay waits for memory, or gets a second window", || {
        let tapped = tapped.lock().unwrap();
        let goes_on = |(_, what, f): &(u64, String, BTreeMap<&str, u64>)| {
            f.contains_key("second") || (what == "history window opens" && f["t_to"] <= NOV_16)
        };
        let reached = tapped.log.iter().any(goes_on);
        async move { reached }
    })
    .await;
    steps_on(&mut role, 5).await;
    assert_eq!(
        opened_in_november(&windows(&role.tapped)),
        [(NOV_16, DEC_1)]
    );
    let told = lines(&role, "history waits for memory of the dedupe map");
    assert_eq!(told.len(), 1, "{told:?}");
    let line = &told[0].1;
    assert_eq!(line["relay"], u64::from(relays[1].0.0));
    assert_eq!((line["second"], line["bytes"]), (NOV_16 - 1, ID));
    assert!(line["left"] < ID, "{line:?}");

    role.release(relays[0].0);
    let (log, sessions) = covered_november(&db, role, &relays, &events).await;
    let in_november: Vec<_> = log.iter().filter(|(_, from, _)| *from < DEC_1).collect();
    let [first, second] = [(NOV_16, DEC_1), (NOV_1, NOV_16)];
    assert_eq!(
        in_november[..3],
        [
            &(true, first.0, first.1),
            &(false, first.0, first.1),
            &(true, second.0, second.1)
        ]
    );
    assert!((1..=HALF).contains(&most_held(&log, &events)), "{log:?}");
    assert_eq!(sessions, [[second, first], [second, first]]);
}

// scheduler::cut_waits_for_the_floor. Property: while a window holds all but less than 1/16 of the memory, a relay that
// is ahead gets no run of ever smaller windows: a range is cut at most once in 30 min of the plan's clock. It does not
// wait for ever either: after that time it gets a window that fits in what is left, though nothing was freed. The log
// names the 1/16 that it waits for. Source of truth: docs/spec/collect.md#dedupe-map ("The least size of a cut"), with
// 1/16 and 1,800 s by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cut_waits_for_the_floor() {
    let db = TempDb::new().await;
    let events = november();
    stored_elsewhere(&db, &events).await;
    let (_net, relays) = two_relays(&db, &events).await;
    // Beside the window of the paged relay: room for about half a day, less than 1/16.
    let room = HALF + 1_500;
    let mut role = held_in_november(&db, &relays, 120, room).await;
    let tapped = Arc::clone(&role.tapped);
    let has = |of: &dyn Fn(&str, &BTreeMap<&str, u64>) -> bool| {
        let tapped = tapped.lock().unwrap();
        tapped.log.iter().any(|(_, what, f)| of(what, f))
    };
    role.until("a window beside the held one", || {
        let beside = has(&|what, f| what == "history window opens" && f["t_to"] <= NOV_16);
        async move { beside }
    })
    .await;
    let opened: Vec<(u64, u64)> = lines(&role, "history window opens")
        .into_iter()
        .filter(|(_, f)| f["t_from"] < DEC_1)
        .map(|(step, f)| (role.plan_s(step), f["t_to"] - f["t_from"]))
        .collect();
    assert_eq!(opened[0].1, 15 * DAY, "{opened:?}");
    for pair in opened.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= 1_800, "{opened:?}");
        assert!(pair[1].1 >= DAY / 4, "{opened:?}");
    }
    role.until("a line that names the floor", || {
        let told = has(&|what, f| {
            what == "history waits for memory of the dedupe map"
                && f["bytes"] == room / 16
                && f["left"] < room / 16
        });
        async move { told }
    })
    .await;
    role.release(relays[0].0);
    role.stop().await;
}

/// One step of the plan at `clock` for paged relays, each an id with its cursor. The sessions of `running` run in each
/// open window; with none, its last one ended at `clock`.
async fn step_at(runner: &mut Runner, clock: u64, relays: &[(u32, u64)], running: &[RelayId]) {
    let relays = relays.iter().map(|&(id, cursor)| plan::Relay {
        id: RelayId(id),
        class: Class::Paged,
        cursor: Some(cursor),
        served: u64::from(id),
        wanted: 0,
        depth_limit: None,
        covered: Vec::new(),
        broad_filters: false,
        probed_at: None,
        refused: Vec::new(),
        recovered: Vec::new(),
        walks_history: true,
    });
    let open = runner.windows.iter().map(|w| plan::Open {
        window: w.window,
        relays: running.to_vec(),
        idle_since: clock,
    });
    let mut inputs = Inputs {
        clock,
        since: OCT_1,
        relays: relays.collect(),
        open: open.collect(),
        credit: CREDIT,
        ways: Ways::free(100),
        nip77: true,
        wanted_start: 1_000_000,
        memory: runner.memory_left(),
        floor: plan::floor(runner.setup.room.windows, runner.cut, clock),
        density: Vec::new(),
    };
    runner.windows_of(&mut inputs).await.unwrap();
}

// scheduler::whole_range_is_no_cut. Property: a range that opens whole is not a cut. With less than 1/16 of the memory
// left, three relays wait for a cut; 20 min after the last one a fourth relay's month fits and opens whole at once, and
// the three still get their cut 30 min after the last one, not 30 min after that month. One cut, then they wait again.
// Source of truth: docs/spec/collect.md#dedupe-map ("The least size of a cut": 1/16, 30 min), the times by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whole_range_is_no_cut() {
    /// The windows that a step at `clock` opens, each open one with a running session.
    async fn opens(runner: &mut Runner, clock: u64, relays: &[(u32, u64)]) -> Vec<(u64, u64)> {
        let before = runner.windows.len();
        step_at(runner, clock, relays, &[RelayId(999)]).await;
        let new = runner.windows[before..].iter();
        new.map(|w| (w.window.t_from, w.window.t_to)).collect()
    }
    let db = TempDb::new().await;
    let mut events = november();
    events.push(event(OCT_15, 0));
    stored_elsewhere(&db, &events).await;
    let (net, _) = two_relays(&db, &[]).await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, None).await;
    bound(&mut runner, 0, HALF + 1_500);
    let cut = opens(&mut runner, START_S, &[(1, DEC_1)]).await;
    assert_eq!(cut, [(NOV_16, DEC_1)]);
    let waiting = [(2, NOV_16), (3, NOV_16 - 5 * DAY), (4, NOV_16 - 9 * DAY)];
    let with_october = [&waiting[..], &[(5, NOV_1)]].concat();
    assert!(opens(&mut runner, START_S + 60, &waiting).await.is_empty());
    let whole = opens(&mut runner, START_S + 1_200, &with_october).await;
    assert_eq!(whole, [(OCT_1, NOV_1)]);
    let mut later = Vec::new();
    for after in [1_799, 1_800, 1_830] {
        later.push(opens(&mut runner, START_S + after, &waiting).await.len());
    }
    assert_eq!(later, [0, 1, 0]);
}

// room::idle_window_gives_way. Property: while a range that a relay needs waits for memory, an idle window that no relay
// of the step needs closes in that step, not 10 min after its last session, and the range opens in the same step. One
// that a ready relay still needs stays, also when it is idle (else the two would load each other away), and so does one
// whose session waits for its final row. Race: the session that ran in the window ends between two steps, while the range
// waits already. Source of truth: docs/spec/collect.md#scheduler (rule 2); the halves of 2023-11 by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_window_gives_way() {
    let db = TempDb::new().await;
    stored_elsewhere(&db, &november()).await;
    let (net, _) = two_relays(&db, &[]).await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, None).await;
    bound(&mut runner, 0, HALF + 1_500);
    let (upper, lower) = ((NOV_16, DEC_1), (NOV_1, NOV_16));
    let busy = [RelayId(999)];
    let still = (1, DEC_1 - 5 * DAY);
    for (case, after, running, ending, relays, want) in [
        ("the first", 0, &[][..], false, &[(1, DEC_1)][..], upper),
        ("it runs", 30, &busy[..], false, &[(2, NOV_16)], upper),
        ("its final row waits", 60, &[], true, &[(2, NOV_16)], upper),
        ("needed", 90, &[], false, &[(2, NOV_16), still], upper),
        ("idle", 120, &[], false, &[(2, NOV_16)], lower),
    ] {
        for w in &mut runner.windows {
            w.ending = ending.then_some(SessionId(1)).into_iter().collect();
        }
        step_at(&mut runner, START_S + after, relays, running).await;
        let open = runner.windows.iter();
        let open: Vec<_> = open.map(|w| (w.window.t_from, w.window.t_to)).collect();
        assert_eq!(open, [want], "{case}");
    }
}

// scheduler::whole_month_when_it_fits. Property: with memory left for the load of a month and the two reads of a day
// beside it, the plan opens the month in one window, and each relay covers it with one session; with room for the
// month but not for the reads, it opens more than one. A session row of the test covers both relays down to the month,
// so their sessions in it start in one step: apart, the first could end and its window close before the second starts.
// Sources of truth: as `windows_fit_the_map`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whole_month_when_it_fits() {
    let walk = |windows| async move {
        let db = TempDb::new().await;
        let events = november();
        stored_elsewhere(&db, &events).await;
        let (_net, relays) = two_relays(&db, &events).await;
        covered_from(&db, 2, relays[0].0, DEC_1).await;
        covered_from(&db, 3, relays[1].0, DEC_1).await;
        let wiring = Wiring {
            room: Room {
                arrival: 0,
                windows,
                ..ROOM
            },
            ..Wiring::default()
        };
        let role = Role::start_with(&db, &relays, NOV_1, wiring).await;
        let (log, sessions) = covered_november(&db, role, &relays, &events).await;
        assert!(most_held(&log, &events) <= windows, "{log:?}");
        (opened_in_november(&log), sessions)
    };
    let month = 30 * A_DAY * ID;
    let (fits, less) = tokio::join!(walk(month + (A_DAY + 1) * READ), walk(month));
    assert_eq!(fits.0, [(NOV_1, DEC_1)]);
    assert_eq!(fits.1, [[(NOV_1, DEC_1)], [(NOV_1, DEC_1)]]);
    assert!(less.0.len() > 1, "{:?}", less.0);
}

// room::window_stays_for_the_final_row. Property: a window with no running session stays open while the final row of
// one of its sessions waits, however long the plan's clock goes on, and closes after it: so the bodies that came for
// the session give their other announcers the `neg` sightings, and no `wanted` row of them stays. R announces 10
// events; the relay of the last sighting, which the role does not run, announced one of them too. Race: the epoch of
// the bodies is acknowledged before the session ends, so only the window holds their ids. Sources of truth:
// docs/spec/collect.md#dedupe-map and #nip77; `wanted` and `sightings`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn window_stays_for_the_final_row() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let (_net, relays) = two_relays(&db, &events).await;
    let r = relays[1].0;
    let other = db
        .store()
        .relay_id(&canonical("wss://other.replay.test").unwrap(), "operator")
        .await
        .unwrap();
    let wiring = Wiring {
        hold_from: vec![(r, Trigger::Fetched)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays[1..], NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    let ids = hex_ids(&events);
    role.until("the bodies written, the end of their request held", || {
        let held = !tapped.lock().unwrap().held_from.is_empty();
        let (db, ids) = (&db, &ids);
        async move { held && sighted(db, r).await == *ids }
    })
    .await;
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) VALUES ($1, $2, now())",
            &[&events[0].id.0.as_slice(), &i32::try_from(other.0).unwrap()],
        )
        .await
        .unwrap();
    let acked = |role: &Role| role.acks.borrow().as_ref().map_or(0, |a| a.epoch);
    // The sightings can be read before their epoch is acknowledged: two epochs later it is, and the stage knows it.
    let written = acked(&role);
    while acked(&role) < written + 3 {
        role.acks.changed().await.unwrap();
    }

    role.hold_finals.send_replace(true);
    role.release(r);
    let ended = || tapped.lock().unwrap().ended.len();
    role.until("the session of 2023-11 ended, its final row held", || {
        let reached = ended() == 2;
        async move { reached }
    })
    .await;
    steps_on(&mut role, 5).await;
    let november = || {
        let mut log = windows(&tapped);
        log.retain(|(_, from, _)| *from < DEC_1);
        log
    };
    assert_eq!(november(), [(true, NOV_1, DEC_1)]);

    role.hold_finals.send_replace(false);
    role.until("no `wanted` row left", || async {
        wanted_rows(&db, r).await + wanted_rows(&db, other).await == 0
    })
    .await;
    role.until("the window closed", || {
        let log = november();
        async move { log == [(true, NOV_1, DEC_1), (false, NOV_1, DEC_1)] }
    })
    .await;
    role.stop().await;
    let of_first = sightings_of(&db, &events[0].id).await;
    assert_eq!(
        of_first,
        BTreeSet::from([(r.0, "req".to_owned()), (other.0, "neg".to_owned())])
    );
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
            arrival: 0,
            windows: left,
            ..ROOM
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
    let log = windows(&role.tapped);
    assert!(
        log.iter()
            .all(|(_, from, to)| !(*from..*to).contains(&full)),
        "{log:?}"
    );
    let told: Vec<BTreeMap<&str, u64>> = {
        let tapped = role.tapped.lock().unwrap();
        let of_it = tapped
            .log
            .iter()
            .filter(|(_, _, f)| f.contains_key("second"));
        of_it.map(|(_, _, f)| f.clone()).collect()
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

// Property: the other entries of the map lower the memory left by 64 B each above the 48 h part of the share, by nothing
// up to it, and never below 0. Source of truth: docs/spec/collect.md#dedupe-map ("The memory left").
#[tokio::test]
async fn other_entries_lower_the_memory_left() {
    let db = TempDb::new().await;
    let (net, _) = two_relays(&db, &[]).await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, None).await;
    bound(&mut runner, 10 * 64, 1_000);
    let mut entries = 0;
    for (up_to, left) in [(0, 1_000), (10, 1_000), (11, 936), (14, 744), (40, 0)] {
        while entries < up_to {
            let id = event(NOV_1, entries);
            assert!(admit::write_map(&runner.parts.map).skip(&id, now_ms()));
            entries += 1;
        }
        assert_eq!(runner.memory_left(), left, "{up_to} entries");
    }
}

// room::little_memory_for_the_sessions. Property: with memory for the lists of 250 wanted ids, less than one walk takes,
// history still covers the month: the walk runs alone, the NIP-77 session waits for it, and each NIP-77 session adds at
// most the rows that fit, ends `no_credit` with nothing covered, and leaves its bodies, so a later one needs fewer. 600
// events of 2023-11 that nobody stored, on a paged and on a NIP-77 relay; hostile to the account: no copy of them is in
// the map, so each id is wanted. Race: both relays are ready at the first step. Sources of truth:
// docs/spec/flow.md#history-memory (630 B a wanted id); `sessions FINAL` and `sightings`, read with the SQL of this file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn little_memory_for_the_sessions() {
    let db = TempDb::new().await;
    let events = november();
    let (_net, relays) = two_relays(&db, &events).await;
    // 250 ids and not fewer: a host takes 18 requests a minute, and each session asks some.
    let wiring = || Wiring {
        room: Room {
            sessions: 250 * 630,
            ..ROOM
        },
        ..Wiring::default()
    };
    // Only the NIP-77 relay first: the bodies of the walk would leave it nothing to want.
    let role = Role::start_with(&db, &relays[1..], NOV_1, wiring()).await;
    covered_november(&db, role, &relays[1..], &events).await;
    let cut = "SELECT count() FROM sessions FINAL WHERE relay = ? AND method = 'neg' AND status = 'no_credit'";
    let cut: u64 = db
        .clickhouse()
        .query(cut)
        .bind(relays[1].0.0)
        .fetch_one()
        .await
        .unwrap();
    assert!(
        cut >= 2,
        "600 ids, at most 250 at a time: {cut} cut sessions"
    );
    let role = Role::start_with(&db, &relays, NOV_1, wiring()).await;
    covered_november(&db, role, &relays, &events).await;
}

// Property: what the role gives history is the rows of the collector share: the 48 h map, and what the pools leave of the
// rest, half of it for the open windows and half for the running sessions. Source of truth: the column "Load test
// machine" of docs/spec/flow.md#permits, in MB: 1,280 of map; a rest of 2,150 less 34, 269 and 269 gives the 1.58 GB
// "left for open windows ... and the lists of the history sessions".
#[test]
fn room_of_the_collector_share() {
    let share = config::Collect {
        socket_room: 3_600,
        live: 2_000,
        history_pool: 1_600,
        events_per_day: 10_000_000,
        map_bytes: 1_280,
        rest: 2_150,
        live_bytes: 34,
        history_cap: 269,
        cold_total: 269,
        cold_per_relay: 32,
    };
    let room = Room {
        arrival: 1_280,
        windows: 789,
        sessions: 789,
    };
    assert_eq!(Room::of(&share), room);
}

// scheduler::four_months_share_little_memory. Property: with less than 1/16 of the memory left beside a window that a
// slow relay holds, the other three months of history still get a window each, the next at most 30 min and one step of
// the plan's clock after the one before, so four slow relays hold four months open at once in the memory. Then the
// three go on: each covers its month while the first window stays open. The windows never pass the memory, and no fifth
// month opens. Hostile: a slow relay in each month. Restricted: memory for less than two days of a month. Sources of
// truth: docs/spec/collect.md#dedupe-map ("The least size of a cut": 1/16, 30 min), #scheduler (rule 2), the seconds
// of the events of the test, `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_months_share_little_memory() {
    const PLAN_STEP_S: u64 = 600;
    let db = TempDb::new().await;
    let tops = [NOV_1, HISTORY[0], HISTORY[1], HISTORY[2]];
    // The first month full, 2 days at the top of each other one: more than the memory beside the first.
    let events: Vec<Event> = days(HISTORY[0], NOV_1)
        .into_iter()
        .chain(tops[1..].iter().flat_map(|top| days(top - 2 * DAY, *top)))
        .collect();
    stored_elsewhere(&db, &events).await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 4,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 4],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let ids: Vec<RelayId> = relays.iter().map(|(r, _)| *r).collect();
    asks_one_month_each(&db, &ids, Class::Paged).await;
    let beside_the_first = 4_000;
    let room = 31 * A_DAY * ID + (A_DAY + 1) * READ + beside_the_first;
    assert!(beside_the_first < room / 16);
    // Each relay gets many small windows: on tokio's clock its host would wait out the 18 requests a minute.
    let wiring = Wiring {
        plan_net: true,
        step_s: PLAN_STEP_S,
        hold_from: ids
            .iter()
            .zip(tops)
            .map(|(&relay, top)| (relay, Trigger::Check(top - 3_600)))
            .collect(),
        room: Room {
            arrival: 0,
            windows: room,
            ..ROOM
        },
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[3], wiring).await;
    let (seen, watcher) = role.hot_months();
    let four = BTreeSet::from_iter(MONTHS[..4].iter().copied());
    let hot = role.hot.clone();
    role.until("four months open", || {
        let open = matches!(&*hot.borrow(), Hot::History(months) if *months == four);
        async move { open }
    })
    .await;
    let opened: Vec<(u64, u64, u64)> = lines(&role, "history window opens")
        .into_iter()
        .filter(|(_, f)| f["t_to"] <= NOV_1)
        .map(|(step, f)| (role.plan_s(step), f["t_from"], f["t_to"]))
        .collect();
    assert_eq!((opened[0].1, opened[0].2), (HISTORY[0], NOV_1));
    let first_tops: Vec<u64> = opened.iter().map(|(_, _, to)| *to).collect();
    assert_eq!(first_tops, tops, "{opened:?}");
    for pair in opened.windows(2) {
        assert!(pair[1].0 - pair[0].0 <= 1_800 + PLAN_STEP_S, "{opened:?}");
    }

    for &relay in &ids[1..] {
        role.release(relay);
    }
    role.until("each of the three covers its month", || async {
        let written = written(&db).await;
        let months = HISTORY[1..4].iter().zip(&tops[1..]);
        ids[1..]
            .iter()
            .zip(months)
            .all(|(r, (from, top))| written.get(&r.0).is_some_and(|ws| holds(ws, *from, *top)))
    })
    .await;
    let log = windows(&role.tapped);
    assert!(
        !log.contains(&(false, HISTORY[0], NOV_1)),
        "the slow relay ended: {log:?}"
    );
    assert!((1..=room).contains(&most_held(&log, &events)), "{log:?}");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().all(|m| m.is_subset(&four)), "{seen:?}");
    role.release(ids[0]);
    role.stop().await;
    watcher.abort();
}
