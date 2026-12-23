//! The windows of history against the memory that the dedupe map has left (docs/spec/collect.md#dedupe-map, "Window
//! load"): a month that does not fit opens in pieces, one that fits opens whole, and a second that never fits stops
//! only the relays that need it. The ids that fill the map are the sightings of a relay that the role does not know.
//! The windows are read from the log of the runner, the sessions from the record with the SQL of this file.

use bigbrotr_core::Class;
use bigbrotr_replay::fixtures;

use super::asks::{covered_from, runner_alone, steps_on, write_class};
use super::neg::wanted_rows;
use super::*;
use crate::collect::memory::tests::Cgroup;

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
    told(&role.tapped, what)
}

fn told(tapped: &Mutex<Tapped>, what: &str) -> Vec<(u64, BTreeMap<&'static str, u64>)> {
    let tapped = tapped.lock().unwrap();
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

/// Waits until each relay has a closed session over every second since 2023-11 and a sighting of each event, and stops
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
                .is_some_and(|ws| holds(ws, NOV_1, SETTLED))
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

/// The role on `relays` from 2023-11-01 with `windows` bytes for the open windows. December is covered, so both relays
/// begin in November at the first step: the clock of the plan goes on whatever the relays do, and a window closes 10 min
/// of it after its last session, before a relay that is late in December comes to it. The map holds no other id: a copy
/// of a history session holds its id only by the window. The session of the paged relay over 2023-11-30 does not end, and
/// its window stays open, until the test releases the relay.
async fn held_in_november(
    db: &TempDb,
    relays: &[(RelayId, RelayUrl)],
    step_s: u64,
    windows: u64,
) -> Role {
    for (n, (relay, _)) in (2..).zip(relays) {
        covered_from(db, n, *relay, DEC_1).await;
    }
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
        room: true,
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
        memory: runner.memory_left(),
        floor: plan::floor(runner.setup.room.windows, runner.cut, clock),
        density: Vec::new(),
    };
    let later = BTreeSet::new();
    runner.windows_of(&mut inputs, &later).await.unwrap();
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
// that a ready relay still needs stays, also when it is idle (else the two would load each other away). Race: the session
// that ran in the window ends between two steps, while the range waits already. Source of truth:
// docs/spec/collect.md#scheduler (rule 2); the halves of 2023-11 by hand.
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
    for (case, after, running, relays, want) in [
        ("the first", 0, &[][..], &[(1, DEC_1)][..], upper),
        ("it runs", 30, &busy[..], &[(2, NOV_16)], upper),
        ("needed", 90, &[], &[(2, NOV_16), still], upper),
        ("idle", 120, &[], &[(2, NOV_16)], lower),
    ] {
        step_at(&mut runner, START_S + after, relays, running).await;
        let open = runner.windows.iter();
        let open: Vec<_> = open.map(|w| (w.window.t_from, w.window.t_to)).collect();
        assert_eq!(open, [want], "{case}");
    }
}

/// The start of the plan clock in milliseconds.
const START_MS: i64 = 1_701_734_400_000;
/// The least room in which `november` opens whole: its bytes on disk say more, so the runner counts its ids.
const COUNTED: u64 = 30 * A_DAY * ID + (A_DAY + 1) * READ;

// Property: after an import a step proves again each open window, once the live range is proven, and counts the ids that
// this adds in the load and in the added entries of the window; while the import can write, and before the live range is
// proven again, the window has no proof and no step loads it. Source of truth: docs/spec/collect.md#proven-ranges ("An
// import beside collect"), #dedupe-map (64 B an entry); the body that this test stores. Race: the import
// ends between two steps, before the load of the live range.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn step_proves_a_window_after_an_import() {
    let db = TempDb::new().await;
    stored_elsewhere(&db, &november()).await;
    let (net, _) = two_relays(&db, &[]).await;
    let (mut runner, _reports, relays) = runner_alone(&db, &net, None).await;
    bound(&mut runner, 0, COUNTED);
    let (map, store) = (
        Arc::clone(&runner.parts.map),
        Arc::clone(&runner.parts.store),
    );
    dedupe::load_live(&store, &map, START_MS).await.unwrap();
    step_at(&mut runner, START_S, &[(relays[0].0, DEC_1)], &[]).await;
    let of = |w: &Win| (w.window.t_from, w.window.t_to, w.load, w.added);
    let ids = 30 * A_DAY;
    let before = (NOV_1, DEC_1, ids * ID, ids);
    assert_eq!(of(&runner.windows[0]), before);
    let never = EventId([7; 32]);
    let seen = || admit::read_map(&map).lookup(&never, NOV_16);
    assert_eq!(seen(), Seen::New);

    admit::write_map(&map).importing(true);
    let e = event(NOV_16 + 7, 99);
    stored_elsewhere(&db, std::slice::from_ref(&e)).await;
    for importing in [true, false] {
        admit::write_map(&map).importing(importing);
        runner.settle().await.unwrap();
        assert_eq!((seen(), of(&runner.windows[0])), (Seen::Unsure, before));
    }
    dedupe::load_live(&store, &map, START_MS).await.unwrap();
    runner.settle().await.unwrap();
    assert_eq!(seen(), Seen::New);
    assert!(admit::read_map(&map).known_id(&e.id).is_some());
    let after = (NOV_1, DEC_1, ids * ID + 64, ids + 1);
    assert_eq!(of(&runner.windows[0]), after);
}

// Property: with provenance `off` a window across the lower end of the live range takes the ids of `events` below that
// end and the ids of the map from there on, one of an epoch in flight too: each once in the set of its sessions and in
// its load, as `measure` counted it, also when `events` holds a body twice. Source of truth: docs/spec/collect.md#proven-ranges ("A window takes what the live
// range holds"), #dedupe-map (112 B an id with no local set); the events of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn window_with_provenance_off() {
    let db = TempDb::new().await;
    let below: Vec<Event> = (0..3).map(|n| event(DEC_1 + DAY + n, n)).collect();
    let live: Vec<Event> = (0..4).map(|n| event(DEC_1 + 3 * DAY + n, n)).collect();
    stored_elsewhere(&db, &[&below[..], &live[..]].concat()).await;
    stored_elsewhere(&db, &below).await;
    let (net, _) = two_relays(&db, &[]).await;
    let (mut runner, _reports, relays) = runner_alone(&db, &net, None).await;
    // Less than the bytes on disk say, so the runner counts the ids.
    bound(&mut runner, 1 << 20, 2_000);
    runner.setup.provenance = false;
    let (map, store) = (
        Arc::clone(&runner.parts.map),
        Arc::clone(&runner.parts.store),
    );
    dedupe::load_live(&store, &map, START_MS).await.unwrap();
    let in_flight = event(DEC_1 + 3 * DAY, 9);
    let copy = admitted(&in_flight, relays[0], Method::Live, crate::date::now_ms()).unwrap();
    admit::write_map(&map).enter(&copy, 7, dedupe::Hold::Arrival);
    step_at(&mut runner, START_S, &[(relays[0].0, START_S)], &[]).await;
    let w = &runner.windows[0];
    assert_eq!((w.window.t_from, w.window.t_to), (DEC_1, START_S));
    assert_eq!((w.load, w.added), (8 * ID, 3));
    let set = admit::read_map(&map).local_set(w.map, relays[0]).unwrap();
    let mut want: Vec<_> = below.iter().chain(&live).chain([&in_flight]).collect();
    want.sort_by_key(|e| (e.created_at, e.id));
    let want: Vec<_> = want.iter().map(|e| (e.created_at, e.id)).collect();
    assert_eq!(set, want);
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

// room::window_closes_before_the_final_row. Property: a window with no running session closes after its idle time also
// while the final row of one of its sessions waits, so its ids hold the memory no longer; and the bodies that came for
// the session have given their other announcers the `neg` sightings by then, and no `wanted` row of them stays. R
// announces 10 events; the relay of the last sighting, which the role does not run, announced one of them too. Race:
// the final row is held, and the window closes before it. Sources of truth: docs/spec/collect.md#dedupe-map and
// #nip77; `wanted`, `sessions` and `sightings`, read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn window_closes_before_the_final_row() {
    let db = TempDb::new().await;
    let events = synthetic(10);
    let (_net, relays) = two_relays(&db, &events).await;
    let r = relays[1].0;
    let other = db
        .store()
        .relay_id(&canonical("wss://other.replay.test").unwrap(), "operator")
        .await
        .unwrap();
    let mut role = Role::start(&db, &relays[1..], NOV_1).await;
    role.hold_neg_end.send_replace(true);
    let tapped = Arc::clone(&role.tapped);
    role.until("the NEG end held, its rows written", || async {
        tapped.lock().unwrap().held.len() == 1 && wanted_rows(&db, r).await == 10
    })
    .await;
    // Only now: the sweep deletes a row that no relay of the role announced.
    db.store()
        .want(other, SystemTime::now(), &[events[0].id])
        .await
        .unwrap();
    role.hold_finals.send_replace(true);
    role.release(r);
    role.until("the window closed", || async {
        let mut log = windows(&tapped);
        log.retain(|(_, from, _)| *from < DEC_1);
        log == [(true, NOV_1, DEC_1), (false, NOV_1, DEC_1)]
    })
    .await;
    assert!(november_neg(&db, r).await.is_none(), "its final row waits");
    role.until("no `wanted` row left", || async {
        wanted_rows(&db, r).await + wanted_rows(&db, other).await == 0
    })
    .await;
    assert_eq!(
        sightings_of(&db, &events[0].id).await,
        BTreeSet::from([(r.0, "req".to_owned()), (other.0, "neg".to_owned())])
    );
    role.hold_finals.send_replace(false);
    role.until("the final row", || async {
        november_neg(&db, r).await.is_some()
    })
    .await;
    role.stop().await;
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
        covers(stopped, full + 1, SETTLED) && covers(other, OCT_1, NOV_1)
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
// up to it, and never below a quarter of the room of the windows while none is open. Source of truth:
// docs/spec/collect.md#dedupe-map ("The memory left").
#[tokio::test]
async fn other_entries_lower_the_memory_left() {
    let db = TempDb::new().await;
    let (net, _) = two_relays(&db, &[]).await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, None).await;
    bound(&mut runner, 10 * 64, 1_000);
    let mut entries = 0;
    for (up_to, left) in [(0, 1_000), (10, 1_000), (11, 936), (14, 744), (40, 250)] {
        while entries < up_to {
            let id = event(NOV_1, entries);
            assert!(admit::write_map(&runner.parts.map).skip(&id, now_ms()));
            entries += 1;
        }
        assert_eq!(runner.memory_left(), left, "{up_to} entries");
    }
}

// room::little_memory_for_the_sessions. Property: with no memory for the lists of the sessions, history still covers the
// month: one walk and one NIP-77 session run at a time, and each NIP-77 session wants the 500 ids that are its own, ends
// `no_credit` with nothing covered, and leaves its bodies, so a later one needs fewer. 1,200 events of 2023-11 that nobody
// stored, on a paged and on a NIP-77 relay; hostile to the account: no copy of them is in the map, so each id is wanted.
// Race: both relays are ready at the first step. Sources of truth: docs/spec/flow.md#history-memory; `sessions FINAL` and
// `sightings`, read with the SQL of this file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn little_memory_for_the_sessions() {
    let db = TempDb::new().await;
    let days = (0..30).map(|d| NOV_1 + d * DAY);
    let events: Vec<Event> = days
        .flat_map(|day| (0..40).map(move |n| event(day + n * 2_000, n)))
        .collect();
    let (_net, relays) = two_relays(&db, &events).await;
    let wiring = || Wiring {
        room: Room {
            sessions: 0,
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
    assert!(cut >= 2, "1,200 ids, 500 at a time: {cut} cut sessions");
    let role = Role::start_with(&db, &relays, NOV_1, wiring()).await;
    covered_november(&db, role, &relays, &events).await;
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
// three keeps the 500 ids that are its own and no more. Hostile: none of their bodies reaches the stage. Race: the five
// are ready at the same step. Restricted: the part of the NIP-77 sessions, at most 1.65 MB, has no room for a fourth,
// so it starts only because the actors of the three are at rest. Source of truth: docs/spec/flow.md#history-memory
// (rules 1 to 4), `sessions FINAL`, 500 × 500 B by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_bodies_stop_no_other_relay() {
    let db = TempDb::new().await;
    // The fetch asks one relay at a time for an id, so each has its own.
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
        room: Room {
            sessions: 2_200_000,
            ..ROOM
        },
        hold_from,
        // At a longer step the hourly revisits use up the 18 requests a minute of a relay.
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
        async move { held == [0, 3 * 500 * 500] }
    })
    .await;
    for relay in slow {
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
        room: Room {
            sessions: 4 * 800_000,
            ..ROOM
        },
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

/// A hold of the memory of history, from one look over the line to its end, so every window closes. The credit is 0 from
/// its start, and stays 0.
pub(super) async fn a_hold(role: &mut Role, name: &str) {
    let map = Arc::clone(&role.map);
    let cgroup = Cgroup::new(name);
    let guard = memory::Guard::new(role.account.clone(), map, cgroup.0.clone());
    cgroup.write(900, 0, "1000");
    assert!(guard.judge().is_some() && guard.held());
    role.credit.set(0);
    cgroup.write(100, 0, "1000");
    role.until("the end of the hold", || {
        let ends = guard.judge().is_some();
        async move { ends }
    })
    .await;
}

/// The final statuses that the runner gave the sessions of `relay` so far, in order.
fn ends(tapped: &Mutex<Tapped>, relay: RelayId) -> Vec<Status> {
    let tapped = tapped.lock().unwrap();
    let of = tapped.ended.iter().filter(|(r, ..)| *r == relay);
    of.map(|(_, status, _)| *status).collect()
}

// room::hold_ends_whatever_one_relay_does. Property: the hold closes every window and ends while a body
// request, a reconciliation and a walk of three relays, which share a window with the 2,000 ids of a fast relay, get no
// answer at all. The session that only waits for its bodies ends `no_credit` in the hold. Then the fast relay covers three
// months, the two relays whose session still runs get no second one, and with their answers all four cover the months; the
// reconciliation that lost its window ends `no_credit`. Hostile: the three relays. Race: the cgroup is over the line for
// one look. Source of truth: docs/spec/flow.md#history-memory ("The hold"), the final rows of the runner, `sessions FINAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_ends_whatever_one_relay_does() {
    let db = TempDb::new().await;
    let named = synthetic_at(60, DEC_1 + DAY);
    let (_a, bodies) = a_relay(&db, 0, named.clone(), Class::Nip77, None).await;
    let others = synthetic_at(60, DEC_1 + 2 * DAY);
    let (_b, neg) = a_relay(&db, 1, others, Class::Nip77, None).await;
    let (_c, walk) = a_relay(&db, 2, one_a_month(), Class::Paged, None).await;
    let many = [synthetic_at(2_000, DEC_1 + 3 * DAY), one_a_month()].concat();
    let (_d, fast) = a_relay(&db, 3, many, Class::Paged, None).await;
    let relays = [bodies, neg, walk, fast];
    let ids = [0, 1, 2, 3].map(|i: usize| relays[i].0);
    let [bodies, neg, walk, fast] = ids;
    let mut hold_from: Vec<(RelayId, Trigger)> = named
        .iter()
        .map(|e| (bodies, Trigger::Copy(e.id)))
        .collect();
    hold_from.push((neg, Trigger::Need));
    hold_from.push((walk, Trigger::Check(START_S - 3_601)));
    let wiring = Wiring {
        hold_from,
        // At a longer step the hourly revisits use up the 18 requests a minute of a relay.
        step_s: 60,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[1], wiring).await;
    let (map, tapped) = (Arc::clone(&role.map), Arc::clone(&role.tapped));
    role.until("three relays that do not answer and 2,000 ids", || {
        let held = &tapped.lock().unwrap().held_from;
        let stands = |r: &RelayId| held.iter().any(|(of, _)| of == r);
        let all = [bodies, neg, walk].iter().all(stands) && admit::read_map(&map).len() >= 2_000;
        async move { all }
    })
    .await;
    a_hold(&mut role, "hold").await;
    let log = windows(&tapped);
    let opened = log.iter().filter(|(opened, ..)| *opened).count();
    assert_eq!(log.len(), 2 * opened, "a window is open: {log:?}");
    assert_eq!(ends(&tapped, bodies), [Status::NoCredit]);
    role.credit.set(CREDIT);
    covered(&db, &mut role, &[fast], HISTORY[1]).await;
    for relay in [neg, walk] {
        let starts = lines(&role, "history session starts");
        let of = starts
            .iter()
            .filter(|(_, f)| f["relay"] == u64::from(relay.0));
        assert_eq!(of.count(), 1, "{relay:?}");
        assert_eq!(ends(&tapped, relay), []);
    }
    for relay in [bodies, neg, walk] {
        role.release(relay);
    }
    covered(&db, &mut role, &ids, HISTORY[1]).await;
    assert_eq!(ends(&tapped, neg)[0], Status::NoCredit);
    role.stop().await;
}

// room::local_set_counts_once. Property: while a NIP-77 session reconciles, the account holds its local set once, 40 B
// an id, beside its first 500 wanted ids. The relay has 500 ids of the set and 10 new ones. Restricted: collect reads
// nothing of the relay from its need list on, so the session does not end. Source of truth:
// docs/spec/flow.md#history-memory ("In the account"), 500 × 40 B and 500 × 500 B by hand; that the actor has one set in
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
    assert_eq!(account.lists(Lists::Neg), 500 * 40 + 500 * 500);
    role.release(relay.0);
    covered(&db, &mut role, &[relay.0], DEC_1).await;
    role.stop().await;
}

// room::lost_window_waits_for_no_body. Property: a NIP-77 session with 60 `wanted` rows, whose end comes after a hold
// closed its window, ends `no_credit` at once and asks no body; its rows stay. Then the relay gets its next session,
// which covers the month, and no row is left. Race: the end comes after the hold. Restricted: credit 0 until the final
// row, so no other request asks for a body. Source of truth: docs/spec/flow.md#history-memory ("The hold"), `wanted`
// and `sessions FINAL` read with SQL, the body requests that the tap passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_window_waits_for_no_body() {
    let db = TempDb::new().await;
    let named = synthetic_at(60, DEC_1 + DAY);
    let (_net, relay) = a_relay(&db, 0, named, Class::Nip77, None).await;
    let relays = std::slice::from_ref(&relay);
    let mut role = Role::start(&db, relays, DEC_1).await;
    role.hold_neg_end.send_replace(true);
    let (relay, tapped) = (relay.0, Arc::clone(&role.tapped));
    role.until("60 rows and the end of the session held", || async {
        let held = !tapped.lock().unwrap().held.is_empty();
        held && wanted_rows(&db, relay).await == 60
    })
    .await;
    a_hold(&mut role, "lost").await;
    role.release(relay);
    role.until("the final row of the session", || {
        let ended = !ends(&tapped, relay).is_empty();
        async move { ended }
    })
    .await;
    assert_eq!(ends(&tapped, relay), [Status::NoCredit]);
    assert_eq!(tapped.lock().unwrap().fetched, [], "a body was asked");
    assert_eq!(wanted_rows(&db, relay).await, 60);
    role.hold_neg_end.send_replace(false);
    role.credit.set(CREDIT);
    covered(&db, &mut role, &[relay], DEC_1).await;
    role.until("no row left", || async {
        wanted_rows(&db, relay).await == 0
    })
    .await;
    role.stop().await;
}

// room::late_bodies_hold_by_window. Property: the 60 bodies of a request that was in flight when a hold ended its session
// are stored, and leave the map once an acknowledged epoch holds them: no window covers them, and no arrival rule holds
// a body of the fetch. Race: the bodies come after the final row of their session. Restricted: credit 0, so no window
// opens again. Source of truth: docs/spec/collect.md#dedupe-map (fill rule 2; "How long an id stays"), `events` and
// `sessions FINAL` read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_bodies_hold_by_window() {
    let db = TempDb::new().await;
    let named = synthetic_at(60, DEC_1 + DAY);
    let (_net, relay) = a_relay(&db, 0, named.clone(), Class::Nip77, None).await;
    let bodies = named.iter().map(|e| (relay.0, Trigger::Copy(e.id)));
    let wiring = Wiring {
        hold_from: bodies.collect(),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, std::slice::from_ref(&relay), DEC_1, wiring).await;
    let (relay, map, tapped) = (relay.0, Arc::clone(&role.map), Arc::clone(&role.tapped));
    role.until("the bodies held", || {
        let held = !tapped.lock().unwrap().held_from.is_empty();
        async move { held }
    })
    .await;
    a_hold(&mut role, "late").await;
    role.until("the final row in the record", || async {
        let ended = "SELECT count() FROM sessions FINAL WHERE relay = ? AND status = 'no_credit'";
        let ended = db.clickhouse().query(ended).bind(relay.0);
        ended.fetch_one::<u64>().await.unwrap() == 1
    })
    .await;
    role.release(relay);
    role.until("60 bodies stored", || async {
        let stored = db.clickhouse().query("SELECT uniqExact(id) FROM events");
        stored.fetch_one::<u64>().await.unwrap() == 60
    })
    .await;
    role.until("no body in the map", || {
        let mut map = admit::write_map(&map);
        map.expire(now_ms());
        let left = map.len();
        async move { left == 0 }
    })
    .await;
    role.stop().await;
}

// room::step_in_a_hold_opens_nothing. Property: a step of the plan that sees a hold opens no window and starts no session,
// though the history credit is not 0 yet, and neither does a revisit whose local set comes then; the step after the hold
// does both. Race: the credit follows the hold a moment later (`flow::Flow::on_memory`). Source of truth:
// docs/spec/flow.md#history-memory ("The hold": the credit is 0 in it, and it ends when no window is open).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn step_in_a_hold_opens_nothing() {
    let db = TempDb::new().await;
    let (net, relay) = a_relay(&db, 0, one_a_month(), Class::Paged, None).await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, Some(HISTORY[1])).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(CREDIT);
    let cgroup = Cgroup::new("step");
    let account = runner.parts.hub.account().clone();
    let guard = memory::Guard::new(account, Arc::clone(&runner.parts.map), cgroup.0.clone());
    cgroup.write(900, 0, "1000");
    assert!(guard.judge().is_some() && guard.held());
    let window = Window {
        t_from: START_S - DAY,
        t_to: START_S,
    };
    let revisit = Revisit {
        window,
        at: START_S,
        walks: None,
        pages: 0,
    };
    runner.revisits.insert(relay.0, revisit.clone());
    let ready = Ready::Set(window, Vec::new());
    runner
        .prepared(relay.0, revisit, ready, memory::Charge::default())
        .await;
    runner.step().await;
    assert_eq!((runner.windows.len(), runner.runs.len()), (0, 0));
    cgroup.write(100, 0, "1000");
    assert!(guard.judge().is_some() && !guard.held());
    runner.step().await;
    assert!(!runner.windows.is_empty());
    assert!(runner.runs.values().all(|r| r.relay == relay.0) && !runner.runs.is_empty());
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// room::lists_leave_with_their_holder. Property: a NIP-77 session that waits only for its bodies holds its own 500 ids
// and the 20 rows of its need sample, and nothing else: the local set went with the reconciliation, and the held
// sightings with the verdict of its samples. After its final row it holds nothing. 500 ids of the relay are in its
// local set, 500 others are known from elsewhere, and 10 are new. Restricted: the bodies do not come until the test has
// read the account. Source of truth: docs/spec/flow.md#history-memory ("In the account"), 500 × 500 B and 20 × 64 B by
// hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lists_leave_with_their_holder() {
    let db = TempDb::new().await;
    let all = synthetic_at(1_010, DEC_1 + DAY);
    let (_net, relay) = a_relay(&db, 0, all.clone(), Class::Nip77, None).await;
    let url = canonical("wss://elsewhere.replay.test").unwrap();
    let elsewhere = db.store().relay_id(&url, "operator").await.unwrap();
    let own = all[..500].iter().map(|e| (e, relay.0));
    let others = all[500..1_000].iter().map(|e| (e, elsewhere));
    sightings_by_writer(&db, &own.chain(others).collect::<Vec<_>>()).await;
    let wiring = Wiring {
        hold_from: vec![(relay.0, Trigger::Fetched)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, std::slice::from_ref(&relay), DEC_1, wiring).await;
    let (account, tapped) = (role.account.clone(), Arc::clone(&role.tapped));
    role.until("the session waits for its bodies", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    assert_eq!(account.lists(Lists::Neg), 500 * 500 + 20 * 64);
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
// Hostile: a relay of 300 B/s, so the body request of the sweep that runs before the walk lasts. Race: the block comes
// while the walk is started and not begun. Source of truth: docs/spec/flow.md#history-memory ("A list leaves the account
// when its holder ends"), `sessions` read with SQL, the log of the runner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_session_leaves_with_its_actor() {
    let db = TempDb::new().await;
    let bodies = synthetic_at(100, NOV_1 - 1_000 * DAY);
    let hostile = bigbrotr_replay::Hostile::Slow { bytes_per_s: 300 };
    let (_net, relay) = a_relay(&db, 0, bodies.clone(), Class::Paged, Some(hostile)).await;
    let ids: Vec<EventId> = bodies.iter().map(|e| e.id).collect();
    let now = SystemTime::now();
    db.store().want(relay.0, now, &ids).await.unwrap();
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

// Property: what the role gives history is the rows of the collector share: the 48 h map, and what the pools and the ids
// of the reconciliations leave of the rest, half of it for the open windows and half for the sessions. Source of truth:
// the column "Load test machine" of docs/spec/flow.md#permits, in MB: 1,280 of map; a rest of 2,150 less 34, 269 and 269
// gives the 1.58 GB of its last row, and less 1/8 of the rest, 268, 1,310.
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
        windows: 655,
        sessions: 655,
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

// room::hold_needs_no_read. Property: the step of the plan that sees a hold closes every window, also when no read of the
// coverage works, so the hold ends. Restricted: the user of collect loses its read of `sessions` while a window is open.
// Source of truth: docs/spec/flow.md#history-memory ("The hold": every window closes at the next step, and it ends when
// no window is open).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_needs_no_read() {
    let db = TempDb::new().await;
    let (net, _relay) = a_relay(&db, 0, one_a_month(), Class::Paged, None).await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, Some(HISTORY[1])).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(CREDIT);
    runner.step().await;
    assert!(!runner.windows.is_empty() && !runner.runs.is_empty());
    let (name, user) = (db.name(), db.user("collect"));
    let revoke = format!("REVOKE SELECT ON {name}.sessions FROM {user}");
    db.clickhouse().query(&revoke).execute().await.unwrap();
    let cgroup = Cgroup::new("no-read");
    let account = runner.parts.hub.account().clone();
    let guard = memory::Guard::new(account, Arc::clone(&runner.parts.map), cgroup.0.clone());
    cgroup.write(900, 0, "1000");
    assert!(guard.judge().is_some() && guard.held());
    runner.step().await;
    assert!(runner.windows.is_empty());
    cgroup.write(100, 0, "1000");
    assert!(guard.judge().is_some() && !guard.held());
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// room::hold_takes_the_rows_of_the_sweep. Property: in a hold the open rows of the sweep that no request carries leave the
// RAM, here 700 of 1,200, and the 500 of the request in flight stay until its end; after the hold the next pass opens
// them again. Race: the request of the relay is in flight at the hold. Source of truth: docs/spec/flow.md#history-memory
// ("The hold": history gives back all that it can), docs/spec/collect.md#sweep-room; 500 ids a request, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_takes_the_rows_of_the_sweep() {
    let db = TempDb::new().await;
    let (net, (relay, _)) = a_relay(&db, 0, Vec::new(), Class::Paged, None).await;
    covered_from(&db, 1, relay, HISTORY[1]).await;
    let ids: Vec<EventId> = (0..1_200_u32)
        .map(|n| {
            let mut id = [0; 32];
            id[..4].copy_from_slice(&n.to_be_bytes());
            EventId(id)
        })
        .collect();
    let now = SystemTime::now();
    db.store().want(relay, now, &ids).await.unwrap();
    let (mut runner, _reports, _) = runner_alone(&db, &net, Some(HISTORY[1])).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(CREDIT);
    runner.step().await;
    assert_eq!((runner.swept(relay), runner.asked.len()), (1_200, 1));
    let cgroup = Cgroup::new("sweep");
    let account = runner.parts.hub.account().clone();
    let guard = memory::Guard::new(account, Arc::clone(&runner.parts.map), cgroup.0.clone());
    cgroup.write(900, 0, "1000");
    assert!(guard.judge().is_some() && guard.held());
    runner.step().await;
    assert_eq!(runner.swept(relay), 500);
    cgroup.write(100, 0, "1000");
    assert!(guard.judge().is_some() && !guard.held());
    runner.step().await;
    assert_eq!((runner.swept(relay), runner.asked.len()), (1_200, 1));
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}
