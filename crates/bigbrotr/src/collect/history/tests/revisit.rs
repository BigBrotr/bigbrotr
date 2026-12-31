//! The revisits of the recent window through the role (docs/spec/collect.md#recent-walk; the pure part is in
//! `scheduler::revisit`): who gets one, when, on which window, and what the quarter of a host cuts off it.

use std::sync::atomic::AtomicBool;

use bigbrotr_core::Kind;
use bigbrotr_core::policy::LiveLists;
use bigbrotr_replay::fixtures::{self, synthetic_at};

use super::super::newest_set;
use super::asks::{live_gap, recoveries, rows, steps_on, walk_reqs, write_class};
use super::relays::{discovered, live_sessions, set_state};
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
        follow: Sockets {
            live: 0,
            history: 20,
        }
        .follow(),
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

/// A closed history row of a relay.
#[derive(Debug)]
struct Ended {
    /// Its `filter` says that it is a revisit.
    revisit: bool,
    status: String,
    asked: (u64, u64),
    written: (u64, u64),
    started_ms: i64,
}

impl Ended {
    /// It covered a window of the history of its relay.
    fn is_month(&self) -> bool {
        !self.revisit && self.status == "ok"
    }
}

/// The closed history rows of `relay` in the order of their start.
async fn ended(db: &TempDb, relay: RelayId) -> Vec<Ended> {
    type Raw = (bool, String, u64, u64, u64, u64, i64);
    let rows: Vec<Raw> = db
        .clickhouse()
        .query(
            "SELECT JSONExtractBool(filter, 'revisit'), toString(status), JSONExtractUInt(filter, 'since'), \
               JSONExtractUInt(filter, 'until') + 1, t_from, t_to, toUnixTimestamp64Milli(started) \
             FROM sessions FINAL WHERE relay = ? AND method IN ('req', 'neg') AND status != 'open' ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    rows.into_iter()
        .map(
            |(revisit, status, since, until, t_from, t_to, started_ms)| Ended {
                revisit,
                status,
                asked: (since, until),
                written: (t_from, t_to),
                started_ms,
            },
        )
        .collect()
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

/// Steps a plan that takes no step of its own until `probe` holds, each time after an epoch: a slow machine gives the
/// relays no more to do.
async fn step_until<F, Fut>(role: &mut Role, what: &str, probe: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..80 {
        if probe().await {
            return;
        }
        role.step_and_epoch().await;
    }
    panic!("not reached in 80 steps: {what}");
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
    // On a slow host the plan clock reaches the next probe of the class, 7 days on, and that asks with no `since`.
    let walks = walk_reqs(&net, 0)
        .into_iter()
        .filter(|(since, _)| *since > 0);
    for (since, until) in walks {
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

/// A kind that no NIP names, so that no list has it before the record does.
const UNLISTED: u16 = 39_123;

fn of_kind(kind: u16, created_at: u64) -> Event {
    let key = &fixtures::keys()[0];
    fixtures::signed(key, created_at, Kind(kind), Vec::new(), String::new())
}

/// The lists of known kinds over a record that holds `kinds`.
fn lists_of(kinds: &[u16]) -> Arc<LiveLists> {
    let policy = KindPolicy::new(&[], Level::Full).unwrap();
    let record = kinds.iter().copied().map(Kind);
    Arc::new(LiveLists::of(&policy, record).unwrap())
}

/// A paged relay that holds `corpus`, cuts its answers at 500 events and has a live socket that asks `lists`, on the clock
/// of the plan.
async fn live_by_list(
    db: &TempDb,
    corpus: Vec<Event>,
    lists: &watch::Sender<Arc<LiveLists>>,
) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>, Role) {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let port = front(net.addr(0), |text| Up::Pass(lower_limit(text, 500))).await;
    let url = canonical(&format!("ws://r0.replay.test:{port}")).unwrap();
    let relays = vec![(db.store().relay_id(&url, "operator").await.unwrap(), url)];
    write_class(db, relays[0].0, Class::Paged).await;
    let first = lists.borrow().clone();
    log(db, &first).await;
    let mut role = Role::start_with(db, &relays, START_S - DAY_S, by_list(lists, 0)).await;
    each_has(&mut role, db, &relays, 1).await;
    (net, relays, role)
}

/// The rows of `lists`, which collect writes before a subscription names one.
async fn log(db: &TempDb, lists: &LiveLists) {
    let both = [&lists.known, &lists.public];
    db.store().log_kind_lists(&both).await.unwrap();
}

fn by_list(lists: &watch::Sender<Arc<LiveLists>>, first_step: u64) -> Wiring {
    Wiring {
        plan_net: true,
        step_s: HOUR_S,
        policy: KindPolicy::new(&[], Level::Full).unwrap(),
        lists: Some(lists.subscribe()),
        first_step,
        ..discovered(1)
    }
}

/// The closed walks of the kinds that joined a list, as status, kinds, events and whether they claim or ask a window.
async fn joined(db: &TempDb, relay: RelayId) -> Vec<(String, String, u64, bool)> {
    let rows = db.clickhouse().query(
        "SELECT toString(status), JSONExtractRaw(filter, 'kept'), found, \
           t_from < t_to OR JSONHas(filter, 'until') FROM sessions FINAL \
         WHERE relay = ? AND status != 'open' AND JSONHas(filter, 'joined') ORDER BY id",
    );
    rows.bind(relay.0).fetch_all().await.unwrap()
}

// Property: at a relay that live reads by a list of kinds, an event of a kind that the list does not name is asked within a
// day, so it is in the record, and one that comes later within the next day. Source of truth: the two events that the relay got
// while its live subscription, which does not match them, was open; `sightings`, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kind_out_of_the_list_is_asked_each_day() {
    let db = TempDb::new().await;
    let (lists, _) = watch::channel(lists_of(&[]));
    assert!(!lists.borrow().known.kinds().contains(&Kind(UNLISTED)));
    let corpus = synthetic_at(20, START_S - 3_000);
    let (net, relays, mut role) = live_by_list(&db, corpus, &lists).await;
    let mut want = BTreeSet::new();
    for day in 0..2 {
        let at = role.plan_s(role.steps());
        let event = of_kind(UNLISTED, at);
        want.extend(hex_ids(std::slice::from_ref(&event)));
        net.publish(0, event);
        clock_at(&mut role, at + DAY_S + 6 * HOUR_S).await;
        let got = sighted(&db, relays[0].0).await;
        assert!(got.is_superset(&want), "day {day}: not asked");
    }
    role.stop().await;
}

// Property: when a kind joins the list, a relay whose live list lacked it is asked for the events of that kind from the start
// of its history, also those that lie under more events than the daily walk reads; for the new kind alone, with no claim, and
// after a restart no more. Source of truth: the event that the relay got while its live subscription, which does not match it, was
// open, below 3,000 others of the same day; `sightings`, read with SQL; the request log of the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_kind_that_joins_the_list_is_asked_from_the_start() {
    let db = TempDb::new().await;
    let (lists, _) = watch::channel(lists_of(&[]));
    let corpus = synthetic_at(20, START_S - 3_000);
    let (net, relays, mut role) = live_by_list(&db, corpus, &lists).await;
    let relay = relays[0].0;
    let at = role.plan_s(role.steps());
    let event = of_kind(UNLISTED, at);
    let want = hex_ids(std::slice::from_ref(&event));
    net.publish(0, event);
    for e in synthetic_at(3_000, at + 600) {
        net.publish(0, e);
    }
    clock_at(&mut role, at + DAY_S + 6 * HOUR_S).await;
    let before = sighted(&db, relay).await.is_superset(&want);
    assert!(!before, "the daily walk reads that far");
    let list = lists_of(&[UNLISTED]);
    log(&db, &list).await;
    lists.send_replace(list);
    // Its next live session has the new list.
    set_state(&db, relay, "dormant").await;
    role.until("the end of its live session", || async {
        live_sessions(&db, relay)
            .await
            .iter()
            .all(|(status, ..)| status != "open")
    })
    .await;
    set_state(&db, relay, "active").await;
    clock_at(&mut role, at + 3 * DAY_S).await;
    let first_step = role.steps();
    role.stop().await;
    assert!(sighted(&db, relay).await.is_superset(&want), "not asked");
    let walks = joined(&db, relay).await;
    let walk = |n| {
        (
            "ok".to_owned(),
            format!("[[{UNLISTED},{UNLISTED}]]"),
            n,
            false,
        )
    };
    assert!(
        !walks.is_empty() && walks.iter().all(|w| *w == walk(1)),
        "{walks:?}"
    );

    let mut role =
        Role::start_with(&db, &relays, START_S - DAY_S, by_list(&lists, first_step)).await;
    steps_on(&mut role, 2 * 24).await;
    role.stop().await;
    assert_eq!(joined(&db, relay).await, walks);
}

// Property: a kind that joins the list is asked too at a relay whose live list lacked it and that has no live place any more:
// its daily walks go on from where the last one stopped, so none of them reaches the event. And no request for the kind asks
// below the configured `since`, although a session of an earlier configuration did. Source of truth: the event that the relay
// got while its live subscription, which does not match it, was open, below 3,000 others; `sightings`, read with SQL; the
// request log of the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_kind_is_asked_out_of_live_and_from_since() {
    let db = TempDb::new().await;
    let since = START_S - DAY_S;
    let (lists, _) = watch::channel(lists_of(&[]));
    let (net, relays, mut role) =
        live_by_list(&db, synthetic_at(20, START_S - 3_000), &lists).await;
    let relay = relays[0].0;
    let at = role.plan_s(role.steps());
    let event = of_kind(UNLISTED, at);
    let want = hex_ids(std::slice::from_ref(&event));
    net.publish(0, event);
    for e in synthetic_at(3_000, at + 600) {
        net.publish(0, e);
    }
    clock_at(&mut role, at + DAY_S + 6 * HOUR_S).await;
    let first_step = role.steps();
    role.stop().await;
    asked_from_0(&db, relay, &lists).await;
    let list = lists_of(&[UNLISTED]);
    log(&db, &list).await;
    lists.send_replace(list);
    let wiring = Wiring {
        follow: Sockets {
            live: 0,
            history: 20,
        }
        .follow(),
        ..by_list(&lists, first_step)
    };
    let mut role = Role::start_with(&db, &relays, since, wiring).await;
    steps_on(&mut role, 2 * 24).await;
    role.stop().await;
    assert!(sighted(&db, relay).await.is_superset(&want), "not asked");
    let counters = net.counters(0);
    let filters = counters.reqs.iter().flat_map(|r| &r.filters);
    let asked: Vec<_> = filters
        .filter(|f| f.kinds.as_ref().is_some_and(|k| k.len() == 1))
        .map(|f| f.since)
        .collect();
    assert!(
        !asked.is_empty() && asked.iter().all(|s| s.is_some_and(|s| s >= since)),
        "{asked:?}"
    );
}

// Property: a walk of joined kinds that its relay ends goes on below where it stopped, so each event of the kind comes,
// however many walks they need, and no walk pays again for what an earlier one read. The relay gives 10 events a page and
// ends each walk after 60 pages, before a spot check would be due, in turn by a `CLOSED` and by its socket; the kind has 1,500
// events. Source of truth: the events that the relay got; `sightings`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_walk_of_a_joined_kind_goes_on() {
    let db = TempDb::new().await;
    let (lists, _) = watch::channel(lists_of(&[]));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(20, START_S - 3_000),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let pages = std::sync::atomic::AtomicU64::new(0);
    let port = front(net.addr(0), move |text| {
        if !text.contains(&format!(r#""kinds":[{UNLISTED}]"#)) {
            return Up::Pass(lower_limit(text, 500));
        }
        match pages.fetch_add(1, Ordering::SeqCst) % 122 {
            60 => closed(text, "error: too many requests"),
            121 => Up::Close,
            _ => Up::Pass(lower_limit(text, 10)),
        }
    })
    .await;
    let url = canonical(&format!("ws://r0.replay.test:{port}")).unwrap();
    let relays = vec![(db.store().relay_id(&url, "operator").await.unwrap(), url)];
    let relay = relays[0].0;
    write_class(&db, relay, Class::Paged).await;
    let first = lists.borrow().clone();
    log(&db, &first).await;
    let mut role = Role::start_with(&db, &relays, START_S - DAY_S, by_list(&lists, 0)).await;
    each_has(&mut role, &db, &relays, 1).await;
    let at = role.plan_s(role.steps());
    // The kind is addressable: each event has an address of its own.
    let key = &fixtures::keys()[0];
    let event = |n: u64| {
        let tags = vec![vec!["d".to_owned(), n.to_string()]];
        fixtures::signed(key, at + n, Kind(UNLISTED), tags, String::new())
    };
    let events: Vec<Event> = (0..1_500).map(event).collect();
    let want = hex_ids(&events);
    for e in events {
        net.publish(0, e);
    }
    for e in synthetic_at(3_000, at + 1_600) {
        net.publish(0, e);
    }
    clock_at(&mut role, at + DAY_S + 6 * HOUR_S).await;
    let first_step = role.steps();
    role.stop().await;
    let list = lists_of(&[UNLISTED]);
    log(&db, &list).await;
    lists.send_replace(list);
    let mut role =
        Role::start_with(&db, &relays, START_S - DAY_S, by_list(&lists, first_step)).await;
    steps_on(&mut role, 5 * 24).await;
    role.stop().await;
    let got = sighted(&db, relay).await;
    let walks = joined(&db, relay).await;
    let missing = want.difference(&got).count();
    assert_eq!(missing, 0, "of 1,500; walks: {walks:?}");
}

// Property: a walk of joined kinds that a kill cut is as if it had not been, also when the relay is asked further back since:
// the event above the old start comes. Source of truth: the event that the relay got while its live subscription, which
// does not match it, was open; `sightings`, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_killed_walk_of_a_joined_kind_starts_again() {
    let db = TempDb::new().await;
    let (lists, _) = watch::channel(lists_of(&[]));
    let (net, relays, mut role) =
        live_by_list(&db, synthetic_at(20, START_S - 3_000), &lists).await;
    let relay = relays[0].0;
    let at = role.plan_s(role.steps());
    let event = of_kind(UNLISTED, at);
    let want = hex_ids(std::slice::from_ref(&event));
    net.publish(0, event.clone());
    for e in synthetic_at(3_000, at + 600) {
        net.publish(0, e);
    }
    clock_at(&mut role, at + DAY_S + 6 * HOUR_S).await;
    // Past the margin of a late row, so the old list counts no more.
    let first_step = role.steps() + 3;
    role.stop().await;
    asked_from_0(&db, relay, &lists).await;
    let list = lists_of(&[UNLISTED]);
    log(&db, &list).await;
    lists.send_replace(list);
    let wiring = Wiring {
        hold_from: vec![(relay, Trigger::Copy(event.id))],
        ..by_list(&lists, first_step)
    };
    let mut role = Role::start_with(&db, &relays, START_S - DAY_S, wiring).await;
    role.until("the open row of the walk", || async {
        let open = "SELECT count() FROM sessions FINAL WHERE status = 'open' AND JSONHas(filter, 'joined')";
        db.clickhouse().query(open).fetch_one::<u64>().await.unwrap() == 1
    })
    .await;
    let first_step = role.steps();
    role.kill().await;
    assert!(!sighted(&db, relay).await.is_superset(&want));
    db.writer().await.close_open_sessions().await.unwrap();

    let since = START_S - 2 * DAY_S;
    let mut role = Role::start_with(&db, &relays, since, by_list(&lists, first_step)).await;
    steps_on(&mut role, 3 * 24).await;
    role.stop().await;
    let walks = joined(&db, relay).await;
    let got = sighted(&db, relay).await;
    assert!(got.is_superset(&want), "not asked: {walks:?}");
}

// Property: a whole walk of a joined kind says nothing of the time below its own start: when the relay is asked further back
// again, where only a session with the old list ever read, the event of the kind there comes. Source of truth: the event that
// the relay holds; `sightings`, read with SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_kind_is_asked_below_the_start_of_a_whole_walk() {
    let db = TempDb::new().await;
    let (lists, _) = watch::channel(lists_of(&[]));
    let event = of_kind(UNLISTED, START_S - 2 * DAY_S);
    let want = hex_ids(std::slice::from_ref(&event));
    let mut corpus = synthetic_at(20, START_S - 3_000);
    corpus.push(event);
    let (_net, relays, mut role) = live_by_list(&db, corpus, &lists).await;
    let relay = relays[0].0;
    steps_on(&mut role, 6).await;
    let first_step = role.steps() + 3;
    role.stop().await;
    // An earlier configuration began two days lower, and its history read them with the old list.
    let (from, to) = (START_S - 3 * DAY_S, START_S - DAY_S);
    let earlier = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         SELECT 1000000, {}, 'anon', 'req', '{{\"since\":{from},\"until\":{},\"listed\":\"{}\",\"kept\":[[1,1]]}}', {from}, {to}, \
           min(started), min(started) + 1, 'ok' FROM sessions",
        relay.0,
        to - 1,
        lists.borrow().known.name()
    );
    db.clickhouse().query(&earlier).execute().await.unwrap();
    let list = lists_of(&[UNLISTED]);
    log(&db, &list).await;
    lists.send_replace(list);
    let mut role = Role::start_with(&db, &relays, to, by_list(&lists, first_step)).await;
    steps_on(&mut role, 2 * 24).await;
    let first_step = role.steps();
    role.stop().await;
    let whole = joined(&db, relay).await;
    assert!(whole.iter().any(|(status, ..)| status == "ok"), "{whole:?}");

    let mut role = Role::start_with(&db, &relays, from, by_list(&lists, first_step)).await;
    steps_on(&mut role, 3 * 24).await;
    role.stop().await;
    let walks: Vec<(String, String)> = db
        .clickhouse()
        .query("SELECT toString(status), filter FROM sessions FINAL WHERE method = 'req' AND status != 'open' ORDER BY id")
        .fetch_all()
        .await
        .unwrap();
    let got = sighted(&db, relay).await;
    assert!(got.is_superset(&want), "not asked: {walks:#?}");
}

/// A session of an earlier configuration asked `relay` from 0 with the list of `lists`.
async fn asked_from_0(db: &TempDb, relay: RelayId, lists: &watch::Sender<Arc<LiveLists>>) {
    let earlier = format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         SELECT 1000000, {}, 'anon', 'req', '{{\"since\":0,\"until\":99,\"listed\":\"{}\"}}', 100, 100, \
           min(started), min(started) + 1, 'interrupted' FROM sessions",
        relay.0,
        lists.borrow().known.name()
    );
    db.clickhouse().query(&earlier).execute().await.unwrap();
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

// Property: a walk that stops early is gone on from the point reached, and no second of its window is lost: the socket
// closes at page 120 of the walk, so the next session asks exactly the rest below the last check, that of page 100; a
// clean stop of collect cuts this one at its page 120 too, and the role that starts again asks exactly the rest of it.
// Every event has its sighting. The relay cuts its pages at 11 events. Source of truth: `sessions FINAL` and `sightings`,
// read with SQL of these tests; docs/spec/collect.md#owed; the events published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rest_is_asked_next() {
    let db = TempDb::new().await;
    let events = synthetic_at(2_600, START_S + 40_000);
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
    let pages = Arc::new(AtomicU64::new(0));
    let asked = Arc::clone(&pages);
    let port = front(net.addr(0), move |text| {
        if !text.starts_with(r#"["REQ""#) || by_id(text) {
            return Up::Pass(text.to_owned());
        }
        match asked.fetch_add(1, Ordering::SeqCst) + 1 {
            120 => Up::Close,
            // No answer: the stop of collect comes first.
            240 => Up::Later(Vec::new()),
            _ => Up::Pass(lower_limit(text, 11)),
        }
    })
    .await;
    let (relays, mut role) = a_day_later(&db, &[port]).await;
    role.until("page 120 of the second session", || async {
        pages.load(Ordering::SeqCst) >= 240
    })
    .await;
    let first_step = role.steps();
    role.stop().await;
    let wiring = Wiring {
        every: Duration::from_millis(50),
        first_step,
        ..no_live_socket()
    };
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring).await;
    each_has(&mut role, &db, &relays, 4).await;
    steps_on(&mut role, 10).await;
    role.stop().await;

    let relay = relays[0].0;
    let rows = ended(&db, relay).await;
    let status: Vec<(bool, &str)> = rows
        .iter()
        .map(|r| (r.revisit, r.status.as_str()))
        .collect();
    let early = (true, "interrupted");
    assert_eq!(status, [(false, "ok"), early, early, (true, "ok")]);
    // The hour below the top of the history is owed as the rest: an event can have come there since.
    let from = rows[0].written.1 - HOUR_S;
    assert!(rows[1].asked.1 >= rows[0].written.1 + DAY_S);
    let mut reached = rows[1].asked.1;
    for r in &rows[1..] {
        assert_eq!(r.asked, (from, reached), "{rows:?}");
        assert!(from <= r.written.0 && r.written.0 < reached, "{rows:?}");
        assert_eq!(r.written.1, reached, "{rows:?}");
        reached = r.written.0;
    }
    assert_eq!(reached, from);
    assert_eq!(sighted(&db, relay).await, hex_ids(&events));
}

/// What follows the walk that left a rest, before the relay answers again.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Then {
    /// The rest fails, then the walk of the next day covers nothing.
    Fails,
    /// The rest fails, then the relay refuses the walk of the next day.
    Refuses,
    /// The relay gets its first live place.
    Live,
    /// The sets of the relay are cut, so that its rest is asked by one that is refused.
    CutSets,
}

/// How a relay with a rest answers its pages.
const WHOLE: u64 = 0;
const CLOSES_AT_120: u64 = 1;
const CLOSES: u64 = 2;
const REFUSES: u64 = 3;
/// It closes at the pages of the first day alone, so not at the recovery of a live session.
const CLOSES_BELOW: u64 = 4;

/// A relay with no live place whose first daily walk its socket ends at page 120, then what `then` says, then a relay that
/// answers: each event of the rest is asked and the time is covered, once `role` has started again or not in between.
async fn rest_after(then: Then, restarts: bool) {
    let db = TempDb::new().await;
    let events = synthetic_at(2_600, START_S + 40_000);
    let class = match then {
        Then::CutSets => ReplayClass::Nip77(Nip77 {
            newest: 5,
            ..Nip77::default()
        }),
        _ => ReplayClass::Paged,
    };
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, class],
        served_log: None,
    })
    .await
    .unwrap();
    let (mode, pages) = (
        Arc::new(AtomicU64::new(CLOSES_AT_120)),
        Arc::new(AtomicU64::new(0)),
    );
    let (says, asked) = (Arc::clone(&mode), Arc::clone(&pages));
    // The last piece that was compared, and whether a question after it came.
    let piece = Mutex::new((u64::MAX, 0, false));
    let port = front(net.addr(1), move |text| {
        let number = |key: &str| {
            let (_, after) = text.split_once(key)?;
            after.split([',', '}']).next()?.parse::<u64>().ok()
        };
        let since = number(r#""since":"#).unwrap_or(0);
        let until = number(r#""until":"#).unwrap_or(u64::MAX);
        let mut piece = piece.lock().unwrap();
        if text.starts_with(r#"["NEG-OPEN""#) {
            *piece = (since, until, false);
        }
        let limit = number(r#""limit":"#);
        // No page: live and a request by ids.
        if !text.starts_with(r#"["REQ""#) || by_id(text) || limit.is_none_or(|l| l == 0) {
            return Up::Pass(text.to_owned());
        }
        // The relay answers the questions after its sets.
        let is_first = !std::mem::replace(&mut piece.2, true);
        if piece.0 == since && (until < piece.1 || is_first) {
            return Up::Pass(lower_limit(text, 21));
        }
        let n = asked.fetch_add(1, Ordering::SeqCst) + 1;
        match says.load(Ordering::SeqCst) {
            CLOSES => Up::Close,
            CLOSES_BELOW if until < START_S + DAY_S => Up::Close,
            CLOSES_AT_120 if n >= 120 => Up::Close,
            REFUSES => closed(text, "restricted: not now"),
            _ => Up::Pass(lower_limit(text, 21)),
        }
    })
    .await;
    // The first relay takes the one live place until it goes.
    let mut relays = Vec::new();
    for (host, port, class) in [
        ("a", net.addr(0).port(), Class::Paged),
        (
            "b",
            port,
            if then == Then::CutSets {
                Class::Nip77
            } else {
                Class::Paged
            },
        ),
    ] {
        let url = canonical(&format!("ws://{host}.replay.test:{port}")).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(&db, relay, class).await;
        relays.push((relay, url));
    }
    let [taker, relay] = [0, 1].map(|i: usize| relays[i].0);
    let wiring = |first_step| Wiring {
        plan_net: true,
        every: Duration::from_millis(50),
        first_step,
        ..discovered(1)
    };
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring(0)).await;
    each_has(&mut role, &db, &relays[1..], 1).await;
    role.skip(DAY_S / STEP_S + 1);
    let covers = async |at: u64| {
        let written = written(&db).await;
        written.get(&relay.0).is_some_and(|w| holds(w, at, at + 1))
    };
    let last = START_S + 40_000 + 2_599;
    role.until("a part of the first daily walk", || covers(last))
        .await;
    assert!(!covers(START_S + 40_000).await, "no rest");
    let next = match then {
        Then::Fails | Then::Refuses => CLOSES,
        Then::Live => CLOSES_BELOW,
        Then::CutSets => CLOSES_AT_120,
    };
    mode.store(next, Ordering::SeqCst);

    let failed = async |status: &str| {
        let rows = ended(&db, relay).await;
        rows.iter()
            .filter(|r| r.revisit && r.status == status && r.written.0 >= r.written.1)
            .count()
    };
    match then {
        Then::Fails | Then::Refuses => {
            role.until("the rest asked in vain", || async {
                failed("interrupted").await >= 1
            })
            .await;
            let (says, status) = match then {
                Then::Fails => (CLOSES, "interrupted"),
                _ => (REFUSES, "refused_auth"),
            };
            mode.store(says, Ordering::SeqCst);
            role.skip(DAY_S / STEP_S + 1);
            let day = START_S + 2 * DAY_S;
            role.until("the walk of the next day in vain", || async {
                let rows = ended(&db, relay).await;
                rows.iter()
                    .any(|r| r.revisit && r.asked.1 >= day && r.status == status)
            })
            .await;
        }
        Then::Live => set_state(&db, taker, "dormant").await,
        Then::CutSets => {
            role.until("a set for the rest", || async {
                failed("refused_size").await >= 3
            })
            .await;
        }
    }
    if then == Then::Live {
        role.until("the first live session", || async {
            !live_sessions(&db, relay).await.is_empty()
        })
        .await;
    }
    if restarts {
        let first_step = role.steps();
        role.stop().await;
        role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring(first_step)).await;
    }
    mode.store(WHOLE, Ordering::SeqCst);
    let lacks = async || {
        hex_ids(&events)
            .difference(&sighted(&db, relay).await)
            .count()
    };
    role.until("every event of the rest", || async { lacks().await == 0 })
        .await;
    role.until("the time of the rest", || covers(START_S + 40_000))
        .await;
    role.stop().await;
}

// Property: what a revisit asked and no session covered is asked until one covers it, whatever comes after it, in one run
// and with a start in between. Source of truth: the 2,600 events that the relay holds, of which the first walk read the
// newest; `sightings` and `sessions FINAL`, read with SQL of these tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rest_outlives_a_failed_walk() {
    for restarts in [false, true] {
        rest_after(Then::Fails, restarts).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rest_outlives_a_refused_walk() {
    for restarts in [false, true] {
        rest_after(Then::Refuses, restarts).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rest_outlives_a_live_place() {
    for restarts in [false, true] {
        rest_after(Then::Live, restarts).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rest_outlives_cut_sets() {
    for restarts in [false, true] {
        rest_after(Then::CutSets, restarts).await;
    }
}

// Property: a revisit that covers nothing stops no history of its relay. One relay closes the socket at each page of its
// recent window: the next window that it is asked ends at least 1 h later, and its older months are covered in between.
// The other one refuses the window with `CLOSED restricted:`: its older months go on too, also after a restart of
// collect, and the next window that it is asked ends at least a day later. The end of an asked window is the clock of
// the plan at the start of its revisit; its row starts later, by the time of the `COUNT`. Race: a page of an
// empty month of the second relay comes 2 s late, so the other relay goes on before it. Hostile: both answer the `COUNT` of the window
// that they then fail. Both refuse a range longer than a month, and the plan steps by hand: so history takes 85 sessions
// and is not at its end when collect stops, however slow the machine is. Source of truth: `sessions FINAL`, read with SQL of these tests;
// docs/spec/collect.md#recent-walk and #history-asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_goes_on_beside_a_failed_revisit() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(30),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 2],
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = Vec::new();
    for i in 0..2 {
        // The relay that refuses gives one page of a month below the corpus late: the page has no event. An empty answer for
        // a month with events that the other relay gave is a false one, and its session ends `inconsistent`.
        let late = AtomicBool::new(false);
        let port = front(net.addr(i), move |text| {
            let number = |key| -> Option<u64> {
                let after = text.split_once(key)?.1;
                after.split([',', '}']).next()?.parse().ok()
            };
            let since = number(r#""since":"#).unwrap_or(0);
            let recent = since >= START_S - HOUR_S;
            let until = number(r#""until":"#).unwrap_or(u64::MAX);
            let long = until != u64::MAX && until - since > 31 * DAY_S;
            if !text.starts_with(r#"["REQ""#) {
                Up::Pass(text.to_owned())
            } else if long {
                closed(text, "restricted: one month at most")
            } else if recent && i == 0 {
                Up::Close
            } else if recent {
                late.store(true, Ordering::SeqCst);
                closed(text, "restricted: not the recent ones")
            } else if until < NOV_1 && late.swap(false, Ordering::SeqCst) {
                let sub = text.split('"').nth(3).unwrap();
                Up::Later(vec![(
                    Duration::from_secs(2),
                    format!(r#"["EOSE","{sub}"]"#),
                )])
            } else {
                Up::Pass(text.to_owned())
            }
        })
        .await;
        let url = canonical(&format!("ws://r{i}.replay.test:{port}")).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(&db, relay, Class::Paged).await;
        relays.push((relay, url));
    }
    // 12 steps an hour.
    const STEP: u64 = 300;
    let wiring = |first_step| Wiring {
        step_s: STEP,
        every: Duration::from_secs(DAY_S),
        first_step,
        ..no_live_socket()
    };
    let mut role = Role::start_with(&db, &relays, 0, wiring(0)).await;
    each_has(&mut role, &db, &relays, 1).await;
    role.skip(DAY_S / STEP + 1);
    let (closes, refuses) = (relays[0].0, relays[1].0);
    step_until(
        &mut role,
        "the second revisit that a closed socket ends, and a month after the refused one",
        || async {
            let asked = ended(&db, closes).await;
            let n = asked.iter().filter(|r| r.revisit).count();
            let goes_on = ended(&db, refuses).await;
            let after = goes_on.iter().skip_while(|r| !r.revisit);
            n >= 2 && after.filter(|r| r.is_month()).count() > 0
        },
    )
    .await;
    let first_step = role.steps();
    role.stop().await;

    // The places of the revisits, and of the months that history covered.
    let revisits = |rows: &[Ended]| -> Vec<usize> {
        let revisits: Vec<usize> = (0..rows.len()).filter(|&n| rows[n].revisit).collect();
        assert!(
            (revisits.iter()).all(|&n| rows[n].written.0 == rows[n].written.1),
            "{rows:?}"
        );
        revisits
    };
    let months = |rows: &[Ended]| rows.iter().filter(|r| r.is_month()).count();
    let rows = ended(&db, closes).await;
    let at = revisits(&rows);
    assert!(months(&rows[at[0]..at[1]]) > 0, "none between: {rows:?}");
    let [first, second] = [&rows[at[0]], &rows[at[1]]];
    assert_eq!(first.status, "interrupted");
    // The window of the next one goes up to its own clock, from the same start, but never from more than 48 h back: a
    // slow machine comes to it that late.
    let oldest = second.asked.1 - 48 * HOUR_S;
    assert_eq!(second.asked.0, first.asked.0.max(oldest));
    assert!(second.asked.1 >= first.asked.1 + HOUR_S, "{rows:?}");

    let rows = ended(&db, refuses).await;
    let at = revisits(&rows);
    assert_eq!(rows[at[0]].status, "refused_auth");
    assert!(months(&rows[at[0]..]) > 0, "none after it: {rows:?}");
    let before = rows.len();
    // The second month past this hour comes from a step after it, and a step starts a revisit that is due first.
    let hour_ms = i64::try_from((rows[at[0]].asked.1 + HOUR_S) * 1_000).unwrap();
    let mut role = Role::start_with(&db, &relays, 0, wiring(first_step)).await;
    step_until(
        &mut role,
        "two older months after the restart, past the hour of a revisit that failed",
        || async {
            let rows = ended(&db, refuses).await;
            let past = |r: &&Ended| r.is_month() && r.started_ms >= hour_ms;
            rows[before..].iter().filter(past).count() >= 2
        },
    )
    .await;
    role.stop().await;
    let rows = ended(&db, refuses).await;
    for pair in revisits(&rows).windows(2) {
        assert!(
            rows[pair[1]].asked.1 >= rows[pair[0]].asked.1 + DAY_S,
            "{rows:?}"
        );
    }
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
    let marks: Vec<bool> = (ended(&db, relay).await.iter())
        .map(|r| r.revisit)
        .collect();
    assert!(!marks[0] && marks[1..].iter().all(|m| *m), "{marks:?}");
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

/// The revisits of `relay` that ended `ok`, oldest first.
async fn ok_revisits(db: &TempDb, relay: RelayId) -> Vec<Ended> {
    revisits(db, relay, "ok").await
}

/// The revisits of `relay` that ended `status`, oldest first.
async fn revisits(db: &TempDb, relay: RelayId, status: &str) -> Vec<Ended> {
    let mut rows = ended(db, relay).await;
    rows.retain(|r| r.revisit && r.status == status);
    rows
}

// Property: a NIP-77 relay that live reads is asked its last 48 h until live has read it, and got an event, since the top
// of such a revisit: the first one is before that, as a top is 10 min before the clock. Then, each hour, it is asked only
// the time from 1 h below its last top. Its twin, which answers every ping and `REQ` and sends no live event, is asked
// 48 h each time: it can be mute. Source of truth: `sessions FINAL`, read with SQL of these tests;
// docs/spec/collect.md#hourly-window, the windows by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nip77_live_relay_asked_from_its_top() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(20, START_S - 60),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default()); 2],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        write_class(&db, *relay, Class::Nip77).await;
    }
    let (talks, mute) = (relays[0].0, relays[1].0);
    let wiring = Wiring {
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring).await;
    let (of, on) = (&db, &net);
    let key = bigbrotr_replay::fixtures::keys()[0];
    let mut sent = 0;
    role.until("six revisits of each relay", move || {
        sent += 1;
        let text = format!("live {sent}");
        let kind = bigbrotr_core::Kind(1);
        let event = bigbrotr_replay::fixtures::signed(&key, START_S - 30, kind, Vec::new(), text);
        on.publish(0, event);
        async move { ok_revisits(of, talks).await.len() >= 6 && ok_revisits(of, mute).await.len() >= 6 }
    })
    .await;
    role.stop().await;
    let is_whole = |r: &Ended| r.asked.0 == r.asked.1 - 48 * HOUR_S;
    let rows = ok_revisits(&db, talks).await;
    let whole = rows.iter().take_while(|r| is_whole(r)).count();
    assert!((1..=3).contains(&whole), "{rows:?}");
    for pair in rows[whole - 1..].windows(2) {
        assert_eq!(pair[1].asked.0, pair[0].asked.1 - HOUR_S, "{rows:?}");
        assert!(pair[1].asked.1 >= pair[0].asked.1 + HOUR_S, "{rows:?}");
    }
    let rows = ok_revisits(&db, mute).await;
    assert!(rows.iter().all(is_whole), "{rows:?}");
}

// Property: a relay that goes mute in live after an event of the day is asked its last 48 h again within two revisits, not
// at the next day only. Failing input: a day of short windows from one event on, in which an event of 30 h ago that comes
// to the mute relay is in no window. Source of truth: `sessions FINAL`, read with SQL of these tests;
// docs/spec/collect.md#hourly-window, the windows by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nip77_relay_that_goes_mute() {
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
    let wiring = Wiring {
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring).await;
    let is_whole = |r: &Ended| r.asked.0 == r.asked.1 - 48 * HOUR_S;
    let (of, on) = (&db, &net);
    let key = bigbrotr_replay::fixtures::keys()[0];
    let mut sent = 0;
    role.until("a short window", move || {
        sent += 1;
        let text = format!("live {sent}");
        let kind = bigbrotr_core::Kind(1);
        let event = bigbrotr_replay::fixtures::signed(&key, START_S - 30, kind, Vec::new(), text);
        on.publish(0, event);
        async move { !ok_revisits(of, relay).await.iter().all(is_whole) }
    })
    .await;
    // One revisit can run, and the last event can be newer than its top.
    let mute = ok_revisits(&db, relay).await.len() + 2;
    role.until("three more", || async {
        ok_revisits(&db, relay).await.len() >= mute + 3
    })
    .await;
    role.stop().await;
    let rows = ok_revisits(&db, relay).await;
    assert!(rows[mute..].iter().all(is_whole), "{rows:?}");
}

// Property: a NIP-77 relay with a live place that live does not read is asked its last 48 h by each revisit: one flagged
// `broad filters refused`, which gets no live subscription; one that ignores `limit:0`, whose live `REQ` asks from now;
// and one that closes the socket of each live `REQ`. Failing input: an event of 30 h ago comes to such
// a relay after the whole revisit of the day, and no window of the hour reaches it. Source of truth: `sessions FINAL`,
// read with SQL of these tests; docs/spec/collect.md#hourly-window, the windows by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relays_that_live_does_not_read() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        // 200 old events in the answer to `limit:0` mark a relay that ignores it.
        corpus: synthetic_at(250, START_S - 3_000),
        relays: 3,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default()); 3],
        served_log: None,
    })
    .await
    .unwrap();
    let ignores = front(net.addr(1), |text| {
        Up::Pass(text.replace(r#""limit":0}"#, r#""limit":500}"#))
    })
    .await;
    let closes = front(net.addr(2), |text| {
        if text.contains(r#""limit":0}"#) {
            Up::Close
        } else {
            Up::Pass(text.to_owned())
        }
    })
    .await;
    let mut relays = Vec::new();
    for port in [net.addr(0).port(), ignores, closes] {
        let url = canonical(&format!("ws://r{port}.replay.test:{port}")).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(&db, relay, Class::Nip77).await;
        relays.push((relay, url));
    }
    let start = UNIX_EPOCH + Duration::from_secs(START_S);
    let flagged = bigbrotr_store::pg::Probe {
        history_filter: None,
        class: Some(Class::Nip77),
        probed_at: Some(start),
        auth_required: Some(false),
        broad_filters_refused: Some(true),
        again_at: None,
    };
    db.store()
        .write_probe(relays[0].0, start, &flagged)
        .await
        .unwrap();
    let wiring = Wiring {
        plan_net: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring).await;
    // The relay that refuses broad filters refuses the question that shows whether its sets are whole.
    let status = |i: usize| if i == 0 { "refused_size" } else { "ok" };
    role.until("four revisits of each relay", || async {
        let mut all = true;
        for (i, (relay, _)) in relays.iter().enumerate() {
            all &= revisits(&db, *relay, status(i)).await.len() >= 4;
        }
        all
    })
    .await;
    role.stop().await;
    for (i, (relay, _)) in relays.iter().enumerate() {
        for r in revisits(&db, *relay, status(i)).await {
            assert_eq!(r.asked.0, r.asked.1 - 48 * HOUR_S, "relay {i}: {r:?}");
        }
    }
}

// Property: a NIP-77 relay that live reads behind a login is asked its last 48 h by each revisit, as those read with no
// key: an event of 30 h ago that live gets there has no other way to the anonymous reader for a day. Its twin, which
// serves live to everyone, gets short windows in the same time, so the live events of this test are enough for them.
// They are older than each window: the sets of the revisits stay empty. Source of truth: `AuthRead` of the replay relay,
// which takes a `NEG-OPEN` without login and no `REQ`, so the question after each set is refused for the login; `sessions
// FINAL`, read with SQL of these tests; docs/spec/collect.md#hourly-window, the windows by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_behind_a_login_shortens_no_window() {
    let db = TempDb::new().await;
    let (mut nets, mut relays) = (Vec::new(), Vec::new());
    for (name, hostile) in [("open", Vec::new()), ("login", vec![Hostile::AuthRead])] {
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus: Vec::new(),
            relays: usize::from(hostile.is_empty()),
            rate: Rate::off(),
            hostile,
            classes: vec![ReplayClass::Nip77(Nip77::default())],
            served_log: None,
        })
        .await
        .unwrap();
        let url = format!("ws://{name}.replay.test:{}", net.addr(0).port());
        let url = canonical(&url).unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        write_class(&db, relay, Class::Nip77).await;
        relays.push((relay, url));
        nets.push(net);
    }
    let (open, login) = (relays[0].0, relays[1].0);
    let signer = bigbrotr_core::sign::Signer::from_secret([200; 32]).unwrap();
    let (_clock, offset) = watch::channel(None);
    let wiring = Wiring {
        plan_net: true,
        auth: Some(Identity::new(Arc::new(signer), offset)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, START_S - HOUR_S, wiring).await;
    let is_whole = |r: &Ended| r.asked.0 == r.asked.1 - 48 * HOUR_S;
    let (of, on) = (&db, &nets);
    let key = bigbrotr_replay::fixtures::keys()[0];
    let mut sent = 0;
    role.until("three short windows and six revisits", move || {
        sent += 1;
        let text = format!("live {sent}");
        let (kind, at) = (bigbrotr_core::Kind(1), START_S - 30 * DAY_S);
        let event = bigbrotr_replay::fixtures::signed(&key, at, kind, Vec::new(), text);
        on.iter().for_each(|net| net.publish(0, event.clone()));
        async move {
            let short = ok_revisits(of, open).await;
            let short = short.iter().filter(|r| !is_whole(r)).count();
            short >= 3 && revisits(of, login, "refused_auth").await.len() >= 6
        }
    })
    .await;
    role.stop().await;
    let behind: u64 = db
        .clickhouse()
        .query("SELECT count() FROM sightings WHERE relay = ? AND method = 'live_auth'")
        .bind(login.0)
        .fetch_one()
        .await
        .unwrap();
    assert!(behind > 0, "live read behind the login");
    let rows = revisits(&db, login, "refused_auth").await;
    assert!(rows.iter().all(is_whole), "{rows:?}");
}

// Property: a walk of the last 48 h behind a login is no whole revisit for the NIP-77 ones, which read with no key, and it
// ends the one before it; the same walk with no login is one. Source of truth: docs/spec/collect.md#hourly-window, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_walk_behind_a_login_is_no_whole_revisit() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let (mut runner, _reports, relays) = super::asks::runner_alone(&db, &net, None).await;
    let relay = relays[0];
    let mut whole_after = |access, hour: u64| {
        let top = START_S + hour * HOUR_S;
        let window = Window {
            t_from: top - 48 * HOUR_S,
            t_to: top,
        };
        let revisit = Revisit {
            what: Again::Recent,
            window,
            at: top,
            walks: None,
            pages: 0,
        };
        runner.revisited((relay, access), &revisit, Status::Ok, window);
        runner.wholes.get(&relay).copied()
    };
    assert_eq!(whole_after(Access::Auth, 0), None);
    assert_eq!(whole_after(Access::Anon, 1), Some(START_S + HOUR_S));
    assert_eq!(whole_after(Access::Auth, 2), None);
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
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
    for most in [1, 4, 5, 50, 299, 300, usize::MAX] {
        let set = newest_set(&store, window, r, true, None, most).await;
        let set = set.unwrap();
        let from = |e: &&Event| e.created_at >= set.from;
        let want: BTreeSet<(u64, EventId)> = events
            .iter()
            .filter(from)
            .map(|e| (e.created_at, e.id))
            .collect();
        assert_eq!(set.ids.len(), want.len(), "{most}");
        assert_eq!(set.ids.iter().copied().collect::<BTreeSet<_>>(), want);
        assert_eq!(set.from == window.t_from, most >= 300, "{most}");
        if most < 5 {
            assert_eq!(set.from, last.t_from, "{most}");
        } else {
            // One second below the last one holds one id, so the set has at least as many as it may.
            assert_eq!(set.ids.len(), most.min(300), "{most}");
        }
    }
}
