//! The revisits of the recent window through the role (docs/spec/collect.md#recent-walk; the pure part is in
//! `scheduler::revisit`): who gets one, when, on which window, and what the quarter of a host cuts off it.

use bigbrotr_replay::fixtures::synthetic_at;

use super::super::newest_set;
use super::asks::{live_gap, recoveries, rows, steps_on, walk_reqs, write_class};
use super::front::{Up, front};
use super::*;

const HOUR_S: u64 = 3_600;
const DAY_S: u64 = 24 * HOUR_S;

/// The plan clock for the actors too, and no live place, as for a relay that found none free: the sockets are the floor
/// of the history pool, of which live takes none.
fn no_live_socket() -> Wiring {
    Wiring {
        plan_net: true,
        runner_starts: true,
        discovered: true,
        sockets: Sockets {
            live: 0,
            history: 20,
        },
        ..Wiring::default()
    }
}

/// The role on the relays `ports` of one host, of class `paged`, none with a live socket: each has had its first
/// history session, on the hour before the start of the plan, and a day has passed since.
async fn a_day_later(db: &TempDb, ports: &[u16]) -> (Vec<(RelayId, RelayUrl)>, Role) {
    let mut relays = Vec::new();
    for port in ports {
        let url = canonical(&format!("ws://one.replay.test:{port}")).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(db, relay, Class::Paged).await;
        relays.push((relay, url));
    }
    let wiring = Wiring {
        every: Duration::from_millis(50),
        ..no_live_socket()
    };
    let mut role = Role::start_with(db, &relays, START_S - HOUR_S, wiring).await;
    each_has(&mut role, db, &relays, 1).await;
    role.skip(DAY_S / STEP_S + 1);
    (relays, role)
}

/// Waits until each of `relays` has `n` closed history rows.
async fn each_has(role: &mut Role, db: &TempDb, relays: &[(RelayId, RelayUrl)], n: usize) {
    role.until("the history rows of each relay", || async {
        let mut all = true;
        for (relay, _) in relays {
            all &= rows(db, *relay).await.len() >= n;
        }
        all
    })
    .await;
}

/// The counts of the relays whose daily walk was cut, as the runner logged them.
fn cut_walks(role: &Role) -> Vec<u64> {
    let tapped = role.tapped.lock().unwrap();
    (tapped.log.iter())
        .filter(|(_, message, _)| message.starts_with("relays whose daily walk"))
        .map(|(.., fields)| fields["relays"])
        .collect()
}

/// A front of relay `i` of `net` that gives each `COUNT` the number `count`, or refuses it with none.
async fn counting(net: &bigbrotr_replay::Handle, i: usize, count: Option<u64>) -> u16 {
    front(net.addr(i), move |text| {
        if !text.starts_with(r#"["COUNT""#) {
            return Up::Pass(text.to_owned());
        }
        let sub = text.split('"').nth(3).unwrap();
        Up::Answer(match count {
            Some(n) => format!(r#"["COUNT","{sub}",{{"count":{n}}}]"#),
            None => format!(r#"["CLOSED","{sub}","unsupported: COUNT"]"#),
        })
    })
    .await
}

// Property: the daily walks of the relays of one host take at most a quarter of its request budget by their `COUNT`s.
// Of two paged relays that count 3,000,000 and 2,000,000, the first gets its whole window, from 1 h below the top of its
// last session, and the second only the newest part that the 478 of 6,480 pages left give; no session claims the older
// part, whose events have no sighting on it, and collect counts one cut relay. No other walk follows in the day. The two
// have no live socket. Hostile: both counts lie, the relays hold 60 events. Source of truth: the arithmetic of
// docs/spec/collect.md#recent-walk by hand; `sessions FINAL` and `sightings`, read with SQL of these tests; the events
// published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_quarter() {
    let db = TempDb::new().await;
    let events = synthetic_at(60, START_S + 40_000);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let ports = [
        counting(&net, 0, Some(3_000_000)).await,
        counting(&net, 1, Some(2_000_000)).await,
    ];
    let (relays, mut role) = a_day_later(&db, &ports).await;
    each_has(&mut role, &db, &relays, 2).await;
    steps_on(&mut role, 10).await;
    assert_eq!(cut_walks(&role), [1]);
    role.stop().await;

    let ok = |t_from, t_to| ("req".to_owned(), "ok".to_owned(), t_from, t_to);
    let whole = rows(&db, relays[0].0).await;
    let (first, top) = (whole[0].3, whole[1].3);
    assert_eq!(
        whole,
        [ok(START_S - HOUR_S, first), ok(first - HOUR_S, top)]
    );
    assert_eq!(sighted(&db, relays[0].0).await, hex_ids(&events));
    let part = rows(&db, relays[1].0).await;
    let (first, top) = (part[0].3, part[1].3);
    let length = (top - (first - HOUR_S)) * 478 / 4_002;
    assert_eq!(part, [ok(START_S - HOUR_S, first), ok(top - length, top)]);
    assert!(top - length > START_S + 40_060);
    assert_eq!(sighted(&db, relays[1].0).await, BTreeSet::new());
}

// Property: a relay that gives no count is walked until the quarter of its host ends. The first relay of the host counts
// what leaves 3 of the 6,480 pages; the second answers `COUNT` with `CLOSED`, and its walk asks 3 pages and ends
// `no_credit` at the point reached: its row covers exactly the stretch it walked, whose events have their sighting, and
// the rest stays unasked. collect counts one cut relay. Source of truth: the request log of the replay relay, which cuts
// its pages at 10 events; `sessions FINAL` and `sightings`, read with SQL of these tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_count_walks_to_the_end_of_the_quarter() {
    let db = TempDb::new().await;
    let events = synthetic_at(60, START_S + 40_000);
    let cap = Hostile::PageCap { events: 10 };
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![cap.clone(), cap],
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let ports = [
        counting(&net, 0, Some((6_480 - 3 - 2) * 500)).await,
        counting(&net, 1, None).await,
    ];
    let (relays, mut role) = a_day_later(&db, &ports).await;
    each_has(&mut role, &db, &relays, 2).await;
    steps_on(&mut role, 10).await;
    assert_eq!(cut_walks(&role), [1]);
    role.stop().await;

    let relay = relays[1].0;
    let part = rows(&db, relay).await;
    assert_eq!(part.len(), 2, "{part:?}");
    let (method, status, from, top) = part[1].clone();
    assert_eq!((method.as_str(), status.as_str()), ("req", "no_credit"));
    let asked: Vec<(u64, u64)> = walk_reqs(&net, 1)
        .into_iter()
        .filter(|(since, until)| *since == part[0].3 - HOUR_S && *until >= part[0].3)
        .collect();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked[0].1, top - 1);
    assert!((START_S + 40_000..START_S + 40_060).contains(&from));
    let walked: Vec<Event> = events
        .iter()
        .filter(|e| e.created_at >= from)
        .cloned()
        .collect();
    assert!(!walked.is_empty() && walked.len() < events.len());
    let sighted = sighted(&db, relay).await;
    assert!(sighted.is_superset(&hex_ids(&walked)));
    assert!(sighted.len() < events.len());
}

// scheduler::paged_live_relay_no_walk. Property: a paged relay with a live socket gets no walk of its recent window in 2
// simulated days, and each window of its live recoveries is still asked. A second one, which reads `limit:0` as its page
// of 500 and holds 250 events of the hour before, gets one walk a day, from 1 h below the top of the one before and due
// 24 h after it: the walk of a recovery window in between puts none off. Hostile: the relay that ignores `limit:0`. Source
// of truth: the request log of each replay relay and `sessions FINAL`, read with SQL of these tests; the windows of
// docs/spec/collect.md#recent-walk by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paged_live_relay_no_walk() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(250, START_S - 3_000),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let ignores = front(net.addr(1), |text| {
        Up::Pass(text.replace(r#""limit":0}"#, r#""limit":500}"#))
    })
    .await;
    let mut relays = Vec::new();
    for port in [net.addr(0).port(), ignores] {
        let url = canonical(&format!("ws://r{port}.replay.test:{port}")).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(&db, relay, Class::Paged).await;
        relays.push((relay, url));
    }
    let wiring = Wiring {
        plan_net: true,
        step_s: HOUR_S,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring).await;
    each_has(&mut role, &db, &relays, 1).await;
    // 8 h into the first day, then 8 h into the second.
    for round in 1..=2 {
        let at = START_S + (round - 1) * DAY_S + 8 * HOUR_S;
        clock_at(&mut role, at).await;
        for (i, (relay, _)) in relays.iter().enumerate() {
            live_gap(&mut role, &db, &net, (i, *relay), |_| Vec::new()).await;
            let n = usize::try_from(round).unwrap();
            role.until("history covers the recovery window", || async {
                let recovered = recoveries(&db, *relay).await;
                recovered.len() == n && inside(&rows(&db, *relay).await, recovered[n - 1].0)
            })
            .await;
        }
    }
    let first_top = rows(&db, relays[1].0).await[0].3;
    clock_at(&mut role, first_top + 2 * DAY_S).await;
    role.until("the second daily walk", || async {
        daily(&db, relays[1].0).await.len() >= 3
    })
    .await;
    role.stop().await;

    let quiet = relays[0].0;
    let recovered = recoveries(&db, quiet).await;
    assert_eq!(recovered.len(), 2);
    assert_eq!(
        daily(&db, quiet).await.len(),
        1,
        "{:?}",
        rows(&db, quiet).await
    );
    for (since, until) in walk_reqs(&net, 0) {
        assert!(
            until < daily(&db, quiet).await[0].1
                || recovered.iter().any(|(s, t, _)| *s <= since && until < *t),
            "[{since}, {until}] is in no recovery window of {recovered:?}"
        );
    }
    let walks = daily(&db, relays[1].0).await;
    for pair in walks.windows(2) {
        assert_eq!(pair[1].0, pair[0].1 - HOUR_S, "{walks:?}");
        assert!(pair[1].1 >= pair[0].1 + DAY_S, "{walks:?}");
    }
}

/// Waits until the plan clock of `role` is at `at`.
async fn clock_at(role: &mut Role, at: u64) {
    let n = at
        .saturating_sub(role.plan_s(role.steps()))
        .div_ceil(role.step_s);
    steps_on(role, n).await;
}

/// A closed `ok` row of `rows` holds the second `at`, with its top above it.
fn inside(rows: &[(String, String, u64, u64)], at: u64) -> bool {
    rows.iter()
        .any(|(_, status, from, to)| status == "ok" && *from <= at && at < *to)
}

/// The covered windows of the sessions of `relay` in no window of its live recoveries: its first one, then its daily
/// walks.
async fn daily(db: &TempDb, relay: RelayId) -> Vec<(u64, u64)> {
    let recovered = recoveries(db, relay).await;
    rows(db, relay)
        .await
        .into_iter()
        .filter(|(_, status, ..)| status == "ok")
        .map(|(.., from, to)| (from, to))
        .filter(|(from, to)| !recovered.iter().any(|(s, t, _)| s <= from && to <= t))
        .collect()
}

// Property: a NIP-77 relay is asked its last 48 h again every hour, so an event that comes to it late, with a
// `created_at` of 20 h before, is in the record with a body: no live socket brings it, and history, which starts 1 h
// before the plan, does not ask it. Each revisit covers 48 h up to its start, at least 1 h after the one before. Source
// of truth: `sessions FINAL`, `sightings` and `events`, read with SQL of these tests; the event published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nip77_relay_asked_each_hour() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(20, START_S - 60),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Nip77).await;
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, no_live_socket()).await;
    each_has(&mut role, &db, &relays, 2).await;
    let late = synthetic_at(1, START_S - 20 * HOUR_S);
    net.publish(0, late[0].clone());
    let id = hex_ids(&late);
    role.until("the late event", || async {
        let stored: u64 = db
            .clickhouse()
            .query("SELECT count() FROM events WHERE id = unhex(?)")
            .bind(id.first().unwrap())
            .fetch_one()
            .await
            .unwrap();
        stored > 0 && sighted(&db, relay).await.is_superset(&id)
    })
    .await;
    role.stop().await;
    let mut rows = rows(&db, relay).await;
    // The stop ends the session that runs.
    rows.pop_if(|(_, status, ..)| status == "interrupted");
    assert_eq!(rows[0].2, START_S - HOUR_S);
    assert!(rows.len() >= 3, "{rows:?}");
    for pair in rows.windows(2) {
        let (method, status, from, to) = &pair[1];
        assert_eq!((method.as_str(), status.as_str()), ("neg", "ok"));
        assert_eq!(*from, to - 48 * HOUR_S, "{rows:?}");
        assert!(*to >= pair[0].3 + HOUR_S, "{rows:?}");
    }
}

// Property: the local set of a NIP-77 revisit is the newest part of its window that fits the ids it may hold, with
// exactly the ids that the record has of the relay there: of 300 ids, one each 576 s of 48 h but for the last 5, which
// share the last second, from the whole window at 300 down to that second, which stays whole when it holds more than it
// may. An id of another relay is in none. Source of truth: the events of the test, filtered by their second.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn newest_set_fits() {
    let db = TempDb::new().await;
    let mut relays = Vec::new();
    for name in ["r", "other"] {
        let url = canonical(&format!("wss://{name}.example")).unwrap();
        relays.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    let (r, other) = (relays[0], relays[1]);
    let window = Window {
        t_from: START_S - 48 * HOUR_S,
        t_to: START_S,
    };
    let last = Window {
        t_from: START_S - 1,
        t_to: START_S,
    };
    let key = &bigbrotr_replay::fixtures::keys()[0];
    let at = |second, n: u64| {
        let kind = bigbrotr_core::Kind(1);
        bigbrotr_replay::fixtures::signed(key, second, kind, Vec::new(), format!("{n}"))
    };
    let events: Vec<Event> = (0..295)
        .map(|n| at(window.t_from + n * 576, n))
        .chain((295..300).map(|n| at(last.t_from, n)))
        .collect();
    let others = [at(last.t_from, 1_000)];
    let copies: Vec<(&Event, RelayId)> = (events.iter().map(|e| (e, r)))
        .chain(others.iter().map(|e| (e, other)))
        .collect();
    sightings_by_writer(&db, &copies).await;
    let store = db.store_as("collect").await;
    for most in [0, 4, 5, 50, 299, 300, usize::MAX] {
        let (part, got) = newest_set(&store, window, r, most, true).await.unwrap();
        let want: BTreeSet<(u64, EventId)> = events
            .iter()
            .filter(|e| part.contains(e.created_at))
            .map(|e| (e.created_at, e.id))
            .collect();
        assert_eq!(got.len(), want.len(), "{most}");
        assert_eq!(got.iter().copied().collect::<BTreeSet<_>>(), want, "{most}");
        assert_eq!(part.t_to, window.t_to, "{most}");
        assert_eq!(part == window, most >= 300, "{most}: {part:?}");
        if most < 5 {
            assert_eq!(part, last, "{most}");
        } else {
            assert!(got.len() <= most, "{most}: {}", got.len());
            assert!(got.len() >= most.min(300) / 4, "{most}: {}", got.len());
        }
    }
}
