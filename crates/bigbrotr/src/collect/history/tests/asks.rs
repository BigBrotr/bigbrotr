//! What history asks a relay through the role (docs/spec/collect.md#history-asks, #recovery-windows): no window at or
//! below one that its relay refused until the next probe, a window refused for its size by paged `REQ`, and the asked
//! window of each live recovery. The record is read with the SQL of this file, the requests from the request log of
//! each replay relay.

use super::neg::lone;
use super::*;

/// The class of `relay`, probed at the plan's first instant with page 500 and no flag, so the role does not probe it.
pub(super) async fn write_class(db: &TempDb, relay: RelayId, class: Class) {
    let start = UNIX_EPOCH + Duration::from_secs(START_S);
    let probe = bigbrotr_store::pg::Probe {
        class: Some(class),
        probed_at: Some(start),
        page: Some(500),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
    };
    db.store().write_probe(relay, start, &probe).await.unwrap();
}

/// The `REQ` filters without `ids` that replay relay `i` received with an `until` below `t`.
fn asked_below(net: &bigbrotr_replay::Handle, i: usize, t: u64) -> usize {
    net.counters(i)
        .reqs
        .iter()
        .flat_map(|q| &q.filters)
        .filter(|f| f.ids.is_none() && f.until.is_some_and(|u| u < t))
        .count()
}

/// The closed history and recovery rows of `relay` as (method, status, t_from, t_to), in order of id.
pub(super) async fn rows(db: &TempDb, relay: RelayId) -> Vec<(String, String, u64, u64)> {
    db.clickhouse()
        .query(
            "SELECT toString(method), toString(status), t_from, t_to FROM sessions FINAL \
             WHERE relay = ? AND method IN ('req', 'neg') AND status != 'open' ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

/// The rows of `relay` with `status`.
async fn with_status(db: &TempDb, relay: RelayId, status: &str) -> usize {
    rows(db, relay)
        .await
        .iter()
        .filter(|(_, s, ..)| s == status)
        .count()
}

/// Four steps of the plan in the time of one of `Wiring::default`: a wait counted in steps is four times shorter, and
/// the plan's clock keeps its speed. So what comes on that clock (the next probe of a relay after 7 days, the end of
/// the month) stays as far from a test that waits on the engines. Each step reads them, so shorter ones save no more.
fn short_steps() -> Wiring {
    Wiring {
        step_s: STEP_S / 4,
        every: Duration::from_millis(50),
        ..Wiring::default()
    }
}

/// Waits until the role has run `n` more steps of the plan.
pub(super) async fn steps_on(role: &mut Role, n: u64) {
    let (steps, to) = (Arc::clone(&role.steps), role.steps() + n);
    role.until(&format!("{n} plan steps"), || {
        let steps = Arc::clone(&steps);
        async move { steps.load(Ordering::SeqCst) >= to }
    })
    .await;
}

// scheduler::refused_window_asked_once. Property: a window that its relay refused with `CLOSED restricted:` is asked
// once for each probe, not once for each step of the plan: from the `CLOSED`, over 20 plan steps and a restart of
// the role, no `REQ` asks below the refused top, and `sessions` holds one `refused_auth` row; after `probed_at` moves
// past the start of that session, the window is asked once more and refused again, and then not again. A paged
// replay relay holds 30 events of 2023-10 and 30 of 2023-11 and answers each `REQ` with an `until` below 2023-11-01
// with `CLOSED restricted:` (`Hostile::RefuseOld`); `since = "all"`. Restricted: the relay refuses what it holds.
// Race: the `refused_auth` row and the next plan step meet in RAM (the runner reads the end before its epoch).
// Oracles: the request log of the replay relay and `sessions FINAL`, read with SQL of this test; the probe moved by
// SQL. The test counts plan steps, never time; it runs on the multi-threaded runtime of the other role tests, since
// the engines answer on the real clock and a paused clock would run the chain's timers on while they answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_window_asked_once() {
    let db = TempDb::new().await;
    let events: Vec<Event> = synthetic_at(30, OCT_15)
        .into_iter()
        .chain(synthetic(30))
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events,
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::RefuseOld { before: NOV_1 }],
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Paged).await;

    let mut role = Role::start_with(&db, &relays, 0, short_steps()).await;
    role.until("the CLOSED of the window below 2023-11-01", || async {
        with_status(&db, relay, "refused_auth").await == 1
    })
    .await;
    assert_eq!(asked_below(&net, 0, NOV_1), 1);
    steps_on(&mut role, 20).await;
    assert_eq!(
        asked_below(&net, 0, NOV_1),
        1,
        "asked again within 20 steps"
    );
    role.stop().await;

    let mut role = Role::start_with(&db, &relays, 0, short_steps()).await;
    steps_on(&mut role, 20).await;
    assert_eq!(
        asked_below(&net, 0, NOV_1),
        1,
        "asked again after a restart"
    );
    let refused: Vec<i64> = db
        .clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(started) FROM sessions FINAL WHERE relay = ? AND status = 'refused_auth'",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(refused.len(), 1);

    // A new probe after that start: the window is asked once more.
    db.postgres()
        .execute(
            "UPDATE relay_status SET probed_at = to_timestamp($1::bigint / 1000.0) WHERE relay = $2",
            &[
                &(refused[0] + 1),
                &i32::try_from(relay.0).unwrap(),
            ],
        )
        .await
        .unwrap();
    role.until("the window asked once more and refused", || async {
        with_status(&db, relay, "refused_auth").await == 2
    })
    .await;
    steps_on(&mut role, 20).await;
    role.stop().await;
    assert_eq!(asked_below(&net, 0, NOV_1), 2);
    let rows = rows(&db, relay).await;
    assert_eq!(
        rows.iter().filter(|(_, s, ..)| s == "refused_auth").count(),
        2,
        "{rows:?}"
    );
    // History covered what is above the refused top, and nothing below it.
    let written = written(&db).await;
    assert!(holds(&written[&relay.0], NOV_1, DEC_1), "{rows:?}");
    assert!(
        written[&relay.0].iter().all(|(f, _)| *f >= NOV_1),
        "{rows:?}"
    );
    // No cursor moves below the refused top.
    assert_eq!(
        cursor(&db, relay).await,
        Some(i64::try_from(NOV_1).unwrap())
    );
}

/// The history cursor `pos` of `relay`; `None`: no row, or NULL.
async fn cursor(db: &TempDb, relay: RelayId) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT pos FROM cursor WHERE relay = $1 AND stream = 'history'",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

// scheduler::refused_size_window_goes_to_req. Property: on a relay without the broad-filters flag, a window that
// NIP-77 refused even at 1 h is asked by paged `REQ`, which covers it, and history goes on below it by NIP-77. A
// NIP-77 replay relay with `max_sync` 0 refuses every set that is not empty; it holds 10 events near the top of
// 2023-12 and 10 near the top of 2023-10, and `since` is 2023-10-31 22:00. `sessions` holds, in order: one `neg` row
// `refused_size` for December, the `req` row that covers it `ok`, the `neg` row `ok` of the empty November, one `neg`
// row `refused_size` for the end of October, the `req` row that covers it `ok`; and every event has a `req` sighting
// on the relay. Restricted: the relay refuses every set with an event. The actors and the host table run on the plan
// clock, so the request budget of the host has room at each step. Oracles: `sessions FINAL` and `sightings`, read with
// SQL of this test; the windows by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_size_window_goes_to_req() {
    let db = TempDb::new().await;
    let since = NOV_1 - 7_200;
    let events: Vec<Event> = synthetic_at(10, START_S - 660)
        .into_iter()
        .chain(synthetic_at(10, NOV_1 - 1_800))
        .collect();
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: events.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77 {
            max_sync: 0,
            ..Nip77::default()
        })],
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
    let mut role = Role::start_with(&db, &relays, since, wiring).await;
    role.until("October covered by REQ", || async {
        rows(&db, relay)
            .await
            .iter()
            .any(|(m, s, f, t)| m == "req" && s == "ok" && *f == since && *t == NOV_1)
    })
    .await;
    steps_on(&mut role, 5).await;
    role.stop().await;
    let mut rows = rows(&db, relay).await;
    let top = rows[0].3;
    assert!(top >= SETTLED, "{rows:?}");
    // Each later hour asks its last 48 h by NIP-77 again, and is refused, or ended by the stop of the role.
    rows.retain(|(m, s, f, t)| {
        let revisit = *t > top;
        assert!(
            !revisit || (m == "neg" && f == t && (s == "refused_size" || s == "interrupted")),
            "{m} {s} {f} {t}"
        );
        !revisit
    });
    let want = |m: &str, s: &str, f: u64, t: u64| (m.to_owned(), s.to_owned(), f, t);
    assert_eq!(
        rows,
        vec![
            want("neg", "refused_size", top, top),
            want("req", "ok", DEC_1, top),
            want("neg", "ok", NOV_1, DEC_1),
            want("neg", "refused_size", NOV_1, NOV_1),
            want("req", "ok", since, NOV_1),
        ]
    );
    let sighted: BTreeSet<String> = db
        .clickhouse()
        .query("SELECT lower(hex(id)) FROM sightings WHERE relay = ? AND method = 'req'")
        .bind(relay.0)
        .fetch_all::<String>()
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(sighted, hex_ids(&events));
}

// scheduler::refused_size_window_asked_in_the_hold (#2164). Property: while the governor holds new NIP-77 sessions
// (`neg` is `hold`), a NIP-77 relay still gets the paged `REQ` of its `refused_size` window, which covers it, and no
// NEG session. A NIP-77 replay relay holds 10 events near the top of a window that it refused for its size before this
// start (its `neg` row, written by the test); `since` is 2023-11-01, so November below that window needs NIP-77 and
// waits. Two `wanted` rows of a relay in its host pause, which no sweep takes away, keep the governor of bound 1 in `hold`
// for the whole test. `sessions` holds the `refused_size` row and the `req` row `ok` from 2023-12-01 to its top, and
// after 10 more plan steps nothing else. Failing input: a runner that takes the held NIP-77 relays out of the plan
// never asks the window. Restricted: the relay refuses every set with an event. Race: the governor ticks beside the
// plan. Oracles: `sessions FINAL`, read with SQL of this file; the `neg` changes that the tap saw; the window by hand;
// docs/spec/flow.md#neg ("The bound holds only the work that adds `wanted` rows"), docs/spec/collect.md#history-asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_size_window_asked_in_the_hold() {
    let db = TempDb::new().await;
    let top = START_S - 3_600;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic_at(10, top - 60),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77 {
            max_sync: 0,
            ..Nip77::default()
        })],
        served_log: None,
    })
    .await
    .unwrap();
    let mut relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Nip77).await;
    let (paused, url) = lone(&db).await;
    relays.push((paused, url.clone()));
    db.store()
        .want(
            paused,
            SystemTime::now(),
            &[EventId([7; 32]), EventId([8; 32])],
        )
        .await
        .unwrap();
    let start_ms = i64::try_from(START_S * 1000).unwrap();
    let mut epoch = testkit::epoch(1);
    epoch.push_session(SessionRow {
        id: SessionId(1),
        relay,
        access: bigbrotr_core::Access::Anon,
        method: SessionMethod::Neg,
        filter: "{}".into(),
        t_from: top,
        t_to: top,
        started_ms: start_ms - 1_000,
        ended_ms: start_ms,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 0,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: false,
        status: Status::RefusedSize,
        compared: 0,
        missing_known: 0,
    });
    let mut writer = db.writer().await;
    testkit::seal(&mut epoch, start_ms, start_ms);
    writer.commit(&epoch).await.unwrap();
    drop(writer);

    let wiring = Wiring {
        plan_net: true,
        paused: vec![url],
        wanted_max: Some(1),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    role.until("the paged walk of the refused window", || async {
        rows(&db, relay).await.iter().any(|(m, ..)| m == "req")
    })
    .await;
    steps_on(&mut role, 10).await;
    let neg = role.tapped.lock().unwrap().neg.clone();
    role.stop().await;
    assert!(neg.is_empty(), "the governor left hold: {neg:?}");
    let want = |m: &str, s: &str, f: u64, t: u64| (m.to_owned(), s.to_owned(), f, t);
    assert_eq!(
        rows(&db, relay).await,
        vec![
            want("neg", "refused_size", top, top),
            want("req", "ok", DEC_1, top),
        ]
    );
}

/// The closed live sessions of `relay`, as their `ended` in Unix ms, oldest first.
pub(super) async fn live_ends(db: &TempDb, relay: RelayId) -> Vec<i64> {
    db.clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(ended) FROM sessions FINAL \
             WHERE relay = ? AND method = 'live' AND status != 'open' ORDER BY ended",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

/// The closed `req` rows of `relay` whose `t_to` is above the second of their `started`, as (`since` of the filter,
/// `t_to`, `found`), oldest first. No other row has that shape, a live recovery has it
/// (docs/spec/collect.md#live, "The session of a recovery"); the tests count the recovery requests in the request
/// log of the relay (`gap_reqs`) to show it.
pub(super) async fn recoveries(db: &TempDb, relay: RelayId) -> Vec<(u64, u64, u64)> {
    db.clickhouse()
        .query(
            "SELECT JSONExtractUInt(filter, 'since'), t_to, found FROM sessions FINAL WHERE relay = ? \
             AND method = 'req' AND status != 'open' AND toInt128(t_to) * 1000 > toUnixTimestamp64Milli(started) \
             ORDER BY id",
        )
        .bind(relay.0)
        .fetch_all()
        .await
        .unwrap()
}

/// The recovery `REQ`s that replay relay `i` received, as their asked seconds `[since, until]`: subscription `gap` or
/// `gap-<n>` (docs/spec/collect.md#live).
fn gap_reqs(net: &bigbrotr_replay::Handle, i: usize) -> Vec<(u64, u64)> {
    net.counters(i)
        .reqs
        .into_iter()
        .filter(|q| q.sub.starts_with("gap"))
        .flat_map(|q| q.filters)
        .map(|f| (f.since.unwrap(), f.until.unwrap()))
        .collect()
}

/// The history `REQ`s with an `until` and no `ids` that replay relay `i` received, as `[since, until]`, in order:
/// the pages of the walks; a spot check asks by `ids`.
pub(super) fn walk_reqs(net: &bigbrotr_replay::Handle, i: usize) -> Vec<(u64, u64)> {
    net.counters(i)
        .reqs
        .into_iter()
        .filter(|q| q.sub.starts_with('h'))
        .flat_map(|q| q.filters)
        .filter(|f| f.ids.is_none())
        .filter_map(|f| f.until.map(|u| (f.since.unwrap_or(0), u)))
        .collect()
}

/// A live gap of replay relay `i`, whose actor is `relay`: the relay stops until its live session is closed, the
/// events that `gap` makes from the end of that session (Unix seconds, the plan clock) are stored on it, and it starts
/// again, so its actor asks the gap with a live recovery. Returns the events.
pub(super) async fn live_gap(
    role: &mut Role,
    db: &TempDb,
    net: &bigbrotr_replay::Handle,
    (i, relay): (usize, RelayId),
    gap: impl Fn(u64) -> Vec<Event>,
) -> Vec<Event> {
    let before = live_ends(db, relay).await.len();
    net.kill(i).await;
    role.until(
        "the live session of the stopped relay is closed",
        || async { live_ends(db, relay).await.len() > before },
    )
    .await;
    let end = live_ends(db, relay).await.last().copied().unwrap();
    let events = gap(u64::try_from(end / 1000).unwrap());
    for e in &events {
        net.publish(i, e.clone());
    }
    net.restart(i).await.unwrap();
    events
}

/// `n` signed events of kind `kind` in the 100 s that end 10 s before `end`, inside the 120 s margin of a recovery, a
/// `p` tag on each kind 1059 as a gift wrap has; `tag` makes them differ from the events of another call.
fn gap_events(n: usize, end: u64, kind: u16, tag: &str) -> Vec<Event> {
    let keys = bigbrotr_replay::fixtures::keys();
    let to = hex::encode(keys[1].x_only_public_key().0.to_byte_array());
    (0..n)
        .map(|j| {
            let tags = if kind == 1059 {
                vec![vec!["p".to_owned(), to.clone()]]
            } else {
                Vec::new()
            };
            bigbrotr_replay::fixtures::signed(
                &keys[j % keys.len()],
                end - 110 + u64::try_from(j % 100).unwrap(),
                bigbrotr_core::Kind(kind),
                tags,
                format!("{tag} {j}"),
            )
        })
        .collect()
}

/// A closed history row of `relay` by `method` holds `[w.0, w.1)` whole and ended `ok`.
async fn covers(db: &TempDb, relay: RelayId, method: &str, w: (u64, u64)) -> bool {
    rows(db, relay)
        .await
        .iter()
        .any(|(m, s, f, t)| m == method && s == "ok" && *f <= w.0 && w.1 <= *t)
}

/// The role on a replay server whose relay `j` plays `relays[j]` (mode, class on the wire, class of its probe), on
/// the plan clock, with `since` one hour before the plan's first instant: the first history session of each relay asks
/// that hour, and only live gaps are left to ask after it. Returns once each relay has a closed history row.
async fn role_on(
    db: &TempDb,
    relays: &[(Hostile, ReplayClass, Class)],
    first_step: u64,
) -> (bigbrotr_replay::Handle, Vec<(RelayId, RelayUrl)>, Role) {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: Vec::new(),
        relays: 0,
        rate: Rate::off(),
        hostile: relays.iter().map(|(h, ..)| h.clone()).collect(),
        classes: relays.iter().map(|(_, c, _)| *c).collect(),
        served_log: None,
    })
    .await
    .unwrap();
    let ids = super::relays(db, &net).await;
    for ((relay, _), (.., class)) in ids.iter().zip(relays) {
        write_class(db, *relay, *class).await;
    }
    let role = restart(db, &ids, first_step).await;
    (net, ids, role)
}

/// The role on `relays` from plan step `first_step` on, as `role_on` starts it; returns once each relay has a closed
/// `req` or `neg` row: before the first live gap, its first history session.
async fn restart(db: &TempDb, relays: &[(RelayId, RelayUrl)], first_step: u64) -> Role {
    let wiring = Wiring {
        plan_net: true,
        first_step,
        ..short_steps()
    };
    let mut role = Role::start_with(db, relays, START_S - 3_600, wiring).await;
    role.until("a closed history row of each relay", || async {
        let mut all = true;
        for (relay, _) in relays {
            all &= !rows(db, *relay).await.is_empty();
        }
        all
    })
    .await;
    role
}

// scheduler::gap_above_page_asked_again. Property: the part of a live gap above the relay's cut is asked again by
// history: a paged and a NIP-77 replay relay cut each answer to a filter without `ids` at 500 events
// (`Hostile::PageCap`); each stops, and 2,000 events of the 100 s before the end of its live session wait on it. The
// recovery of each gets 500; then a history session of the relay's class covers the asked window of the recovery `ok`,
// the record has a sighting of each of the 2,000 events on that relay, and no history `req` row has its `t_to` above
// the second of its `started`: the rows of that shape are as many as the recovery requests in the request log.
// Hostile: both relays cut below the page of the walk. Oracles: `sessions FINAL` and `sightings`, read with SQL of
// this test; the request log of each replay relay; the events published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gap_above_page_asked_again() {
    let db = TempDb::new().await;
    let cap = Hostile::PageCap { events: 500 };
    let classes = [
        (cap.clone(), ReplayClass::Paged, Class::Paged),
        (cap, ReplayClass::Nip77(Nip77::default()), Class::Nip77),
    ];
    let (net, relays, mut role) = role_on(&db, &classes, 0).await;
    for (i, ((relay, _), (.., class))) in relays.iter().zip(&classes).enumerate() {
        let events = live_gap(&mut role, &db, &net, (i, *relay), |end| {
            gap_events(2_000, end, 1, &format!("gap {i}"))
        })
        .await;
        role.until("the recovery is closed", || async {
            !recoveries(&db, *relay).await.is_empty()
        })
        .await;
        let recovered = recoveries(&db, *relay).await;
        assert_eq!(recovered.len(), 1);
        let (since, t_to, found) = recovered[0];
        assert_eq!(found, 500, "the recovery gets the cut");
        let method = if *class == Class::Paged { "req" } else { "neg" };
        role.until(
            "history covers the asked window of the recovery",
            || async { covers(&db, *relay, method, (since, t_to)).await },
        )
        .await;
        role.until("a sighting of each event of the gap", || async {
            sighted(&db, *relay).await.is_superset(&hex_ids(&events))
        })
        .await;
    }
    role.stop().await;
    for (i, (relay, _)) in relays.iter().enumerate() {
        assert_eq!(recoveries(&db, *relay).await.len(), gap_reqs(&net, i).len());
    }
}

// scheduler::recovery_window_after_restart. Property: the window of a recovery whose final row is acknowledged
// survives a crash of the role before history asked it: after the restart it is asked and covered, and of two
// overlapping recovery windows no second is asked again once covered. A paged replay relay answers each `REQ` with an
// `until` by `CLOSED restricted:` (`Hostile::RefuseOld`) during the first gap, so that recovery ends without `EOSE`
// and keeps the gap start; the second gap's recovery asks again from that start, with a cut at 500
// (`Hostile::PageCap`), so its window holds the first. The history credit is 0 until the crash: no history session
// starts. Race: the crash between the acknowledged row and the plan step that would ask it. Oracles: `sessions FINAL`
// and `sightings`, read with SQL of this test; the request log of the replay relay, whose walk pages ask each second of
// the window once: their `until`s never go up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_window_after_restart() {
    let db = TempDb::new().await;
    let classes = [(
        Hostile::PageCap { events: 500 },
        ReplayClass::Paged,
        Class::Paged,
    )];
    let (net, relays, mut role) = role_on(&db, &classes, 0).await;
    let relay = relays[0].0;
    role.credit.set(0);
    let walked = walk_reqs(&net, 0).len();
    net.set_hostile(0, Some(Hostile::RefuseOld { before: u64::MAX }))
        .unwrap();
    let first = live_gap(&mut role, &db, &net, (0, relay), |end| {
        gap_events(300, end, 1, "first")
    })
    .await;
    role.until("the refused recovery is closed", || async {
        recoveries(&db, relay).await.len() == 1
    })
    .await;
    net.set_hostile(0, Some(Hostile::PageCap { events: 500 }))
        .unwrap();
    let second = live_gap(&mut role, &db, &net, (0, relay), |end| {
        gap_events(300, end, 1, "second")
    })
    .await;
    role.until("the second recovery is closed", || async {
        recoveries(&db, relay).await.len() == 2
    })
    .await;
    let windows = recoveries(&db, relay).await;
    assert_eq!(windows[0].0, windows[1].0, "the kept start: {windows:?}");
    assert!(windows[0].1 < windows[1].1, "{windows:?}");
    let window = (windows[1].0, windows[1].1);
    assert_eq!(
        walk_reqs(&net, 0).len(),
        walked,
        "history asked at credit 0"
    );
    let at = role.steps();
    role.kill().await;

    let mut role = restart(&db, &relays, at).await;
    role.until("history covers the recovery windows", || async {
        covers(&db, relay, "req", window).await
    })
    .await;
    let events: Vec<Event> = first.into_iter().chain(second).collect();
    role.until("a sighting of each event of both gaps", || async {
        sighted(&db, relay).await.is_superset(&hex_ids(&events))
    })
    .await;
    steps_on(&mut role, 20).await;
    role.stop().await;
    let pages: Vec<u64> = walk_reqs(&net, 0)[walked..]
        .iter()
        .filter(|(_, u)| window.0 <= *u && *u < window.1)
        .map(|(_, u)| *u)
        .collect();
    assert!(!pages.is_empty());
    assert!(
        pages.windows(2).all(|p| p[1] <= p[0]),
        "a second asked again: {pages:?}, window {window:?}, rows {:?}",
        rows(&db, relay).await
    );
    assert_eq!(gap_reqs(&net, 0).len(), 2);
}

// scheduler::recovery_window_keeps_cursor. Property: a session on a recovery window moves no history cursor. Two
// paged replay relays, each with two live gaps one simulated day apart. Relay 0: its `cursor.pos` after its first
// history session is unchanged by each session on a recovery window. Relay 1, restricted: it answers each `REQ` with
// an `until` in the first 20 `STEP_S` of the plan by `CLOSED restricted:` (`Hostile::RefuseOld`), so its first session
// is refused: its `pos` is NULL after that session, after an `ok` session on a recovery window, and after a restart
// of the role and a move of `probed_at` that asks the refused window again. Both: no `REQ` with an `until` asks a
// second above the top of the relay's first history session and outside the asked windows of its recoveries.
// Oracles: `cursor` read with SQL of this test; `sessions FINAL`; the request log of each replay relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_window_keeps_cursor() {
    let db = TempDb::new().await;
    let before = START_S + 20 * STEP_S;
    let classes = [
        (
            Hostile::PageCap { events: 500 },
            ReplayClass::Paged,
            Class::Paged,
        ),
        (
            Hostile::RefuseOld { before },
            ReplayClass::Paged,
            Class::Paged,
        ),
    ];
    let (net, relays, mut role) = role_on(&db, &classes, 0).await;
    let (open, shut) = (relays[0].0, relays[1].0);
    // The cursor commits in PostgreSQL with the epoch of the row, after the row is in ClickHouse.
    let pos = Some(i64::try_from(START_S - 3_600).unwrap());
    role.until("the cursor of the first session of relay 0", || async {
        cursor(&db, open).await == pos
    })
    .await;
    assert_eq!(with_status(&db, shut, "refused_auth").await, 1);
    assert_eq!(cursor(&db, shut).await, None);
    for round in 0..2 {
        // Round 0 starts its gap past the refused span of relay 1, so its window lies above it. Round 1 starts a day
        // later, when a daily walk would be due. The clock skips there: each step reads the engines, and a day of steps
        // takes minutes on a busy host.
        let now = role.plan_s(role.steps());
        let to = if round == 0 { before } else { now + 86_400 };
        role.skip(to.saturating_sub(now) / role.step_s + 1);
        steps_on(&mut role, 3).await;
        for (i, (relay, _)) in relays.iter().enumerate() {
            live_gap(&mut role, &db, &net, (i, *relay), |end| {
                gap_events(50, end, 1, &format!("round {round} relay {i}"))
            })
            .await;
            role.until("the recovery is closed", || async {
                recoveries(&db, *relay).await.len() == round + 1
            })
            .await;
            let (since, t_to, _) = recoveries(&db, *relay).await[round];
            role.until("history covers the recovery window", || async {
                covers(&db, *relay, "req", (since, t_to)).await
            })
            .await;
        }
        assert_eq!(cursor(&db, open).await, pos, "round {round}");
        assert_eq!(cursor(&db, shut).await, None, "round {round}");
    }
    let at = role.steps();
    role.stop().await;

    let mut role = restart(&db, &relays, at).await;
    let refused: i64 = db
        .clickhouse()
        .query(
            "SELECT toUnixTimestamp64Milli(started) FROM sessions FINAL WHERE relay = ? AND status = 'refused_auth'",
        )
        .bind(shut.0)
        .fetch_one()
        .await
        .unwrap();
    db.postgres()
        .execute(
            "UPDATE relay_status SET probed_at = to_timestamp($1::bigint / 1000.0) WHERE relay = $2",
            &[&(refused + 1), &i32::try_from(shut.0).unwrap()],
        )
        .await
        .unwrap();
    role.until("the refused window asked again and refused", || async {
        with_status(&db, shut, "refused_auth").await == 2
    })
    .await;
    steps_on(&mut role, 20).await;
    role.stop().await;
    assert_eq!(cursor(&db, open).await, pos);
    assert_eq!(cursor(&db, shut).await, None);

    for (i, (relay, _)) in relays.iter().enumerate() {
        let first_top = rows(&db, *relay).await[0].3;
        let gaps = gap_reqs(&net, i);
        assert_eq!(gaps.len(), 2, "relay {i}");
        for (since, until) in walk_reqs(&net, i) {
            if until < first_top {
                continue;
            }
            let from = since.max(first_top);
            assert!(
                gaps.iter().any(|&(f, u)| f <= from && until <= u),
                "relay {i} asked [{from}, {until}] outside {gaps:?}"
            );
        }
    }
}

// scheduler::recovery_window_hostile. Property: a relay that cuts each answer at 100 events, below its `page` of 500,
// gives its recovery 100 of the 500 events of its gap, and history walks the asked window of that recovery to a
// sighting of every event. Hostile: the cut below the page (`Hostile::PageCap`). Restricted: 100 of the events are of
// kind 1059 with a `p` tag, and each gets its sighting. No spot check could ask one of them: this relay serves every
// event to the walk, so no known id is missing, and a restricted id is never in a sample
// (spot::restricted_never_sampled). Oracles: `sessions FINAL` and `sightings`, read with SQL of this test; the events
// published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_window_hostile() {
    let db = TempDb::new().await;
    let classes = [(
        Hostile::PageCap { events: 100 },
        ReplayClass::Paged,
        Class::Paged,
    )];
    let (net, relays, mut role) = role_on(&db, &classes, 0).await;
    let relay = relays[0].0;
    let events = live_gap(&mut role, &db, &net, (0, relay), |end| {
        gap_events(400, end, 1, "note")
            .into_iter()
            .chain(gap_events(100, end, 1059, "wrap"))
            .collect()
    })
    .await;
    role.until("the recovery is closed", || async {
        !recoveries(&db, relay).await.is_empty()
    })
    .await;
    let (since, t_to, found) = recoveries(&db, relay).await[0];
    assert_eq!(found, 100, "the recovery gets the cut");
    role.until(
        "history covers the asked window of the recovery",
        || async { covers(&db, relay, "req", (since, t_to)).await },
    )
    .await;
    role.until("a sighting of each event of the gap", || async {
        sighted(&db, relay).await.is_superset(&hex_ids(&events))
    })
    .await;
    role.stop().await;
    assert_eq!(events.iter().filter(|e| e.kind.0 == 1059).count(), 100);
    assert_eq!(gap_reqs(&net, 0).len(), 1);
}

/// A runner with no task of its own on the relays of `net`, each with its actor, and `since`: the test runs its steps.
/// The reports of the actors wait unread in the returned channel.
pub(super) async fn runner_alone(
    db: &TempDb,
    net: &bigbrotr_replay::Handle,
    since: Option<u64>,
) -> (Runner, mpsc::Receiver<Report>, Vec<RelayId>) {
    let relays = super::relays(db, net).await;
    let map = admit::SharedMap::default();
    let (hub, toward, _) = Hub::new();
    let ids: Arc<dyn Ids> = Arc::new(StoreIds {
        block: tokio::sync::Mutex::new(db.writer().await.session_ids()),
    });
    let shared = super::super::super::shared(
        Arc::new(Loopback {
            down: BTreeSet::new(),
        }),
        Guard::default(),
        Arc::clone(&ids),
        (
            (
                Limits::start(512 << 10),
                Arc::new(KindPolicy::all(Level::Full)),
            ),
            None,
        ),
        admit::fingerprints(&map),
        // No stage reads the reports, so no NIP-77 session waits for samples that nobody gives.
        (
            None,
            Duration::ZERO,
            false,
            bigbrotr_net::neg::ListRoom::of_rest(1 << 30),
        ),
        (Arc::new(TokioClock::default()), &NetMetrics::default()),
    );
    let pool = Pool::new(64 << 20, 64 << 20, 64 << 20);
    let (sink, reports) = mpsc::channel(512);
    let spawn: Spawn = {
        let (shared, pool, sink) = (shared.clone(), pool.clone(), sink.clone());
        Box::new(move |id, url, stored| {
            super::acting(id, url, stored, shared.clone(), pool.clone(), sink.clone())
        })
    };
    let actors: Actors = Arc::new(RwLock::new(
        relays
            .iter()
            .map(|(id, url)| (*id, spawn(*id, url.clone(), Some(actor::Stored::default()))))
            .collect(),
    ));
    let board = Board::default();
    for (id, url) in &relays {
        board.add(*id, url.clone(), 0);
    }
    let mut registry = Registry::default();
    let runner = Runner::new(
        Parts {
            store: Arc::new(db.store_as("collect").await),
            hub,
            toward,
            stage: mpsc::channel(512).0,
            actors,
            board,
            spawn,
            lookup: Arc::new(|_| Box::pin(async { vec![super::LOOPBACK] })),
            shares: Shares::default(),
            ids,
            map,
            credit: pool.credit(),
            table: shared.table.clone(),
            unserved: metrics::register(&mut registry).unserved_ids,
            hot: watch::channel(Hot::History(BTreeSet::new())).0,
            tally: crate::collect::stages::Tally::default(),
            neg: watch::channel(bigbrotr_store::governor::Neg::MayStart).1,
            keys: watch::channel(bigbrotr_store::writer::WantedKeys {
                waiting: 0,
                limit: 1_000_000,
            })
            .1,
        },
        Setup {
            listed: Some(relays.iter().map(|(_, u)| u.as_str().to_owned()).collect()),
            networks: vec![Network::Clearnet],
            seeds: Arc::default(),
            sockets: super::SOCKETS,
            since,
            provenance: true,
            kinds: None,
            every: Duration::from_millis(200),
            visit: Duration::MAX,
            slow: Duration::MAX,
            clock: Arc::new(std::time::SystemTime::now),
            room: ROOM,
            wanted: WantedRows::of(u64::MAX),
        },
    );
    (
        runner,
        reports,
        relays.into_iter().map(|(id, _)| id).collect(),
    )
}

/// The windows that the runner keeps in RAM, of all relays.
fn held(runner: &Runner) -> Vec<bigbrotr_core::Window> {
    runner.recovered.values().flatten().copied().collect()
}

// Property: the runner keeps in RAM only the recovery windows that the stage sent and the last store read did not hold,
// so the list stays bounded however many recoveries a relay has: 1,000 recoveries of one relay, one a minute. With
// `since = "none"` it keeps none, also with no plan step. With `since` set, after a step whose store read holds the
// 1,000 rows, it keeps only the one window whose row the store does not hold yet. Race: the window of a recovery whose
// epoch waits is kept until the read holds it. Source of truth: docs/spec/collect.md#recovery-windows (with `since =
// "none"` history asks no recovery window); the rows that the test writes by SQL as the record of acknowledged
// epochs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovery_windows_bounded() {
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
    let window = |i: u64| bigbrotr_core::Window {
        t_from: START_S + i * 60 - 120,
        t_to: START_S + i * 60 + 1,
    };
    for since in [None, Some(0)] {
        let (mut runner, _reports, relays) = runner_alone(&db, &net, since).await;
        let relay = relays[0];
        if since.is_some() {
            db.clickhouse()
                .query(&format!(
                    "INSERT INTO sessions (id, relay, method, filter, t_from, t_to, started, ended, status) \
                     SELECT 1000000 + number, ?, 'req', \
                       concat('{{\"since\":', toString({START_S} + number * 60 - 120), ',\"until\":', \
                         toString({START_S} + number * 60), '}}'), \
                       {START_S} + number * 60 + 1, {START_S} + number * 60 + 1, \
                       fromUnixTimestamp64Milli(toInt64(({START_S} + number * 60) * 1000)), \
                       fromUnixTimestamp64Milli(toInt64(({START_S} + number * 60) * 1000)), 'interrupted' \
                     FROM numbers(1000)"
                ))
                .bind(relay.0)
                .execute()
                .await
                .unwrap();
            let stored = runner.parts.store.recoveries().await.unwrap();
            assert_eq!(stored[&relay], (0..1_000).map(window).collect::<Vec<_>>());
        }
        for i in 0..1_001 {
            runner
                .toward(Toward::Recovered {
                    relay,
                    window: window(i),
                })
                .await;
        }
        match since {
            None => assert!(held(&runner).is_empty(), "since none"),
            Some(_) => assert_eq!(held(&runner).len(), 1_001),
        }
        runner.step().await;
        let expected = match since {
            None => Vec::new(),
            Some(_) => vec![window(1_000)],
        };
        assert_eq!(held(&runner), expected, "since {since:?}");
        for a in read_actors(&runner.parts.actors).values() {
            a.stop(Stop::Removed);
        }
    }
}

// Property (#606, review of PR #1920 at 7981a8aa): a body request that credit 0 stops ends its NEG session `no_credit`
// (docs/spec/collect.md#scheduler, "Budget"), and the relay failed nothing: its history wait and its NEG error count
// stay as they were (docs/spec/collect.md#history-wait: `no_credit` adds nothing), and the wanted row keeps its attempts
// (docs/spec/collect.md#nip77: only an id asked and not served is a failed attempt). One NIP-77 replay relay holds one
// event of 2023-10, and a row covers it down to 2023-11, so the plan gives it October. Its session reconciles `ok` with
// that id to fetch; the credit falls to 0 before the runner hears the end, so the body request does not go out. Before
// the fix the session ended `interrupted` by its own close: one failure in the wait (2 s, the first wait of the failure
// ladder) and one NEG error. Restricted: the wanted row stays, with no attempt. Race: the credit comes back, and the
// plan step 1 s later on its clock gives the relay its window again: no wait holds it back. Source of truth: the
// request log of the replay relay; the `wanted` rows by SQL; the table of docs/spec/collect.md#history-wait; the first
// wait of `core::retry::failure`, 2 s ± 20%, longer than the 1 s of the second step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetch_at_credit_0_is_no_credit() {
    const JAN_1: u64 = 1_704_067_200;
    let db = TempDb::new().await;
    let corpus = synthetic_at(1, OCT_15);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let (mut runner, mut reports, relays) = runner_alone(&db, &net, Some(OCT_1)).await;
    let relay = relays[0];
    write_class(&db, relay, Class::Nip77).await;
    let start_ms = i64::try_from(START_S * 1000).unwrap();
    let jan_ms = i64::try_from(JAN_1 * 1000).unwrap();
    let mut epoch = testkit::epoch(1);
    epoch.push_session(SessionRow {
        id: SessionId(1 << 40),
        relay,
        access: bigbrotr_core::Access::Anon,
        method: SessionMethod::Neg,
        filter: "{}".into(),
        t_from: NOV_1,
        // A history row starts at its `t_to` or later (`Store::covered`).
        t_to: JAN_1,
        started_ms: jan_ms,
        ended_ms: jan_ms + 1_000,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 0,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: false,
        status: Status::Ok,
        compared: 0,
        missing_known: 0,
    });
    let mut writer = db.writer().await;
    testkit::seal(&mut epoch, start_ms, start_ms);
    writer.commit(&epoch).await.unwrap();
    drop(writer);
    let clock = Arc::new(AtomicU64::new(START_S));
    runner.setup.clock = {
        let clock = Arc::clone(&clock);
        Arc::new(move || UNIX_EPOCH + Duration::from_secs(clock.load(Ordering::SeqCst)))
    };
    let (stage, mut finals) = mpsc::channel(16);
    runner.parts.stage = stage;
    // The pool of `runner_alone` starts at credit 0, where the plan starts no session.
    runner.parts.credit.set(64 << 20);
    runner.step().await;
    let mut need = Vec::new();
    let end = loop {
        match next_report(&mut reports).await {
            Report::Need { ids, .. } => need.extend(ids),
            Report::SessionEnd(e) if e.method == Method::Neg => break e,
            _ => {}
        }
    };
    assert_eq!((end.status, need.clone()), (Status::Ok, vec![corpus[0].id]));
    runner
        .parts
        .store
        .want(relay, std::time::SystemTime::now(), &need)
        .await
        .unwrap();
    let set = u64::try_from(need.len()).unwrap();
    runner.parts.hub.wants(end.session, set, &need);
    runner.parts.credit.set(0);
    runner.toward(Toward::End(end.clone())).await;
    let fetched = loop {
        if let Report::Fetched {
            session,
            relay: of,
            missed,
            unsent,
            refused,
            budget,
            violation,
            ..
        } = next_report(&mut reports).await
        {
            break Toward::Fetched {
                session,
                relay: of,
                missed,
                unsent,
                refused,
                budget,
                violation,
            };
        }
    };
    runner.toward(fetched).await;
    let Some(Report::SessionEnd(last)) = finals.recv().await else {
        panic!("want the final row of the session");
    };
    assert_eq!(last.session, end.session);
    assert!(last.window.is_empty(), "a no_credit end covers nothing");
    // The status, the history wait 1 ms after the end on the plan's clock, the NEG errors, the attempts of the row.
    assert_eq!(
        (
            last.status,
            runner.ladder.waits(relay, START_S * 1000 + 1),
            runner.neg_errors.get(&relay).copied().unwrap_or(0),
            super::attempts(&db, relay).await,
        ),
        (Status::NoCredit, false, 0, vec![0])
    );
    let bodies_asked = net
        .counters(0)
        .reqs
        .iter()
        .filter(|q| q.filters.iter().any(|f| f.ids.is_some()))
        .count();
    assert_eq!(bodies_asked, 0, "a body request went out at credit 0");

    runner.parts.credit.set(64 << 20);
    clock.store(START_S + 1, Ordering::SeqCst);
    runner.step().await;
    assert!(
        runner
            .runs
            .values()
            .any(|r| r.relay == relay && r.window == end.window),
        "the relay waits"
    );
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

/// 2024-01-01 00:00 UTC: after the plan's clock.
const JAN_1: u64 = 1_704_067_200;

/// A `neg` row of `relay` that covers `[t_from, JAN_1)`, in the epoch `n`, so the plan asks nothing of it there.
pub(super) async fn covered_from(db: &TempDb, n: u64, relay: RelayId, t_from: u64) {
    let start_ms = i64::try_from(START_S * 1000).unwrap();
    let jan_ms = i64::try_from(JAN_1 * 1000).unwrap();
    let mut epoch = testkit::epoch(n);
    epoch.push_session(SessionRow {
        id: SessionId(1 << 40),
        relay,
        access: bigbrotr_core::Access::Anon,
        method: SessionMethod::Neg,
        filter: "{}".into(),
        t_from,
        // A history row starts at its `t_to` or later (`Store::covered`).
        t_to: JAN_1,
        started_ms: jan_ms,
        ended_ms: jan_ms + 1_000,
        found: 0,
        missing: 0,
        remote_ids: 0,
        bytes: 0,
        messages: 0,
        pages: 0,
        rejected: Vec::new(),
        unserved: Vec::new(),
        tls: false,
        status: Status::Ok,
        compared: 0,
        missing_known: 0,
    });
    let mut writer = db.writer().await;
    testkit::seal(&mut epoch, start_ms, start_ms);
    writer.commit(&epoch).await.unwrap();
}

/// The next report of an actor of `runner_alone`, with a guard against a hang. Each piece of a NIP-77 session is taken,
/// and its need sample passes.
pub(super) async fn next_report(reports: &mut mpsc::Receiver<Report>) -> Report {
    let mut report = tokio::time::timeout(DEADLINE, reports.recv())
        .await
        .expect("a report of the actor")
        .expect("the actor runs");
    match &mut report {
        Report::Need { ids, reply, .. } => {
            let _ = std::mem::replace(reply, oneshot::channel().0).send(actor::Took {
                taken: true,
                wanted: u64::try_from(ids.len()).unwrap(),
                room: u64::MAX,
            });
        }
        Report::Checked { reply, .. } => {
            if let Some(reply) = reply.take() {
                let _ = reply.send(actor::Judged::Passed);
            }
        }
        _ => {}
    }
    report
}

/// The end of the next body request of `relay`, as the stage gives it to the runner, with its reject counts.
async fn fetched_of(
    reports: &mut mpsc::Receiver<Report>,
    relay: RelayId,
) -> (Toward, BTreeMap<String, u32>) {
    loop {
        if let Report::Fetched {
            session,
            relay: of,
            missed,
            unsent,
            refused,
            budget,
            rejected,
            violation,
        } = next_report(reports).await
            && of == relay
        {
            let t = Toward::Fetched {
                session,
                relay,
                missed,
                unsent,
                refused,
                budget,
                violation,
            };
            return (t, rejected);
        }
    }
}

/// The 10 events of 2023-10 of the relays of the two tests below.
const FORGED: usize = 10;

/// A runner alone on one NIP-77 replay relay in `Hostile::ForgedCopy` that holds `FORGED` events of 2023-10, with
/// `since` 2023-10-01 and the credit of the harness; the relay is covered from `t_from`. Its body requests break the 1%
/// rule: each body comes twice, the second with another, invalid signature, so the last copy of `FORGED` ids is the
/// 10th bad of 20.
async fn forging_relay(
    db: &TempDb,
    t_from: u64,
) -> (
    Runner,
    mpsc::Receiver<Report>,
    RelayId,
    Vec<Event>,
    bigbrotr_replay::Handle,
) {
    let corpus = synthetic_at(FORGED, OCT_15);
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.clone(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::ForgedCopy],
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let (mut runner, reports, relays) = runner_alone(db, &net, Some(OCT_1)).await;
    let relay = relays[0];
    write_class(db, relay, Class::Nip77).await;
    covered_from(db, 1, relay, t_from).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    // The pool of `runner_alone` starts at credit 0, where the plan starts no session and the sweep reads no page.
    runner.parts.credit.set(64 << 20);
    (runner, reports, relay, corpus, net)
}

/// The history wait of `relay` after a first violation at the plan's first instant: 15 min ± 20%
/// (`core::retry::violation`), so it runs 12 min after and has ended 18 min after.
fn violation_wait(runner: &Runner, relay: RelayId) -> (bool, bool) {
    let at = START_S * 1000;
    (
        runner.ladder.waits(relay, at + 12 * 60_000 - 1),
        runner.ladder.waits(relay, at + 18 * 60_000),
    )
}

/// The delete of the void rows of `session`, before its final row: no row of `relay` is left.
async fn void_rows_deleted(runner: &mut Runner, relay: RelayId, session: SessionId) {
    let deleted = tokio::time::timeout(DEADLINE, runner.deleted_rx.recv());
    assert_eq!(deleted.await.expect("the delete ends"), Some(session));
    let rows = runner.parts.store.wanted_count(relay).await.unwrap();
    assert_eq!(rows, 0, "a violation voids the rows of its session");
    runner.deleted(session).await;
}

// Property (#2046, the record review of `verification` on #612): a body request of a NEG session to its own relay that
// breaks the 1% rule ends the session `violation`, which covers nothing, and gives the relay the violation wait, as a
// session that breaks it does (docs/spec/collect.md#verification, #history-wait). F covers down to 2023-11, so the plan
// gives it October; its session reconciles `ok` with its 10 ids to fetch, and F sends each body twice, the second with
// an invalid signature. Hostile: 10 bad signatures in 20 copies. Source of truth: the bound of the rule (more than 1%
// and at least 10, written here; the exact bound is `fetch::one_percent_rule` of the net crate), the table of
// docs/spec/collect.md#history-wait and the first wait of `core::retry::violation`, 15 min ± 20%.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fetch_violation_ends_session() {
    let db = TempDb::new().await;
    let (mut runner, mut reports, relay, corpus, _net) = forging_relay(&db, NOV_1).await;
    let (stage, mut finals) = mpsc::channel(16);
    runner.parts.stage = stage;
    runner.step().await;
    let mut need = Vec::new();
    let end = loop {
        match next_report(&mut reports).await {
            Report::Need { ids, .. } => need.extend(ids),
            Report::SessionEnd(e) if e.method == Method::Neg => break e,
            _ => {}
        }
    };
    need.sort_unstable();
    let mut ids: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    ids.sort_unstable();
    assert_eq!((end.status, need.clone()), (Status::Ok, ids));
    runner
        .parts
        .store
        .want(relay, std::time::SystemTime::now(), &need)
        .await
        .unwrap();
    let set = u64::try_from(need.len()).unwrap();
    runner.parts.hub.wants(end.session, set, &need);
    runner.toward(Toward::End(end.clone())).await;
    let (fetched, rejected) = fetched_of(&mut reports, relay).await;
    let Toward::Fetched { violation, .. } = &fetched else {
        unreachable!()
    };
    assert!(*violation);
    assert_eq!(rejected, BTreeMap::from([("bad_sig".to_owned(), 10)]));
    runner.toward(fetched).await;
    void_rows_deleted(&mut runner, relay, end.session).await;
    let Some(Report::SessionEnd(last)) = finals.recv().await else {
        panic!("want the final row of the session");
    };
    assert_eq!(last.session, end.session);
    assert_eq!(last.status, Status::Violation);
    assert!(last.window.is_empty(), "a violation covers nothing");
    assert_eq!(violation_wait(&runner, relay), (true, false));
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: a body of a kind at `skip` that came before credit 0 cut the answer answers its id: the id is not asked
// again, and the session ends as with any body that came, not `no_credit` (docs/spec/collect.md#nip77, "Unserved ids").
// The report has the id as unsent, as the actor does not know whether it is the id of its content; the map does, or
// not: hostile, another id of the relay came under a skipped kind with a false id, so the map holds nothing of it, and
// the session ends `no_credit`. Source of truth: the two events, made here; the rule by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn skipped_body_before_credit_0() {
    for forged in [false, true] {
        let db = TempDb::new().await;
        let key = &bigbrotr_replay::fixtures::keys()[0];
        let e =
            bigbrotr_replay::fixtures::signed(key, OCT_15, Kind(20_001), Vec::new(), String::new());
        let net = bigbrotr_replay::Server::spawn(Config {
            corpus: vec![e.clone()],
            relays: 1,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: vec![ReplayClass::Nip77(Nip77::default())],
            served_log: None,
        })
        .await
        .unwrap();
        let (mut runner, mut reports, relays) = runner_alone(&db, &net, Some(OCT_1)).await;
        let relay = relays[0];
        write_class(&db, relay, Class::Nip77).await;
        covered_from(&db, 1, relay, NOV_1).await;
        runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
        runner.parts.credit.set(64 << 20);
        let (stage, mut finals) = mpsc::channel(16);
        runner.parts.stage = stage;
        runner.step().await;
        let end = loop {
            match next_report(&mut reports).await {
                Report::SessionEnd(end) if end.method == Method::Neg => break end,
                _ => {}
            }
        };
        let now = std::time::SystemTime::now();
        runner.parts.store.want(relay, now, &[e.id]).await.unwrap();
        runner.parts.hub.wants(end.session, 1, &[e.id]);
        runner.toward(Toward::End(end.clone())).await;
        let (_, _) = fetched_of(&mut reports, relay).await;
        let mut came = e.clone();
        if forged {
            came.content = "another".to_owned();
        }
        let held =
            crate::collect::admit::write_map(&runner.parts.map).skip(&came, crate::date::now_ms());
        assert_eq!(held, !forged);
        let cut = Toward::Fetched {
            session: end.session,
            relay,
            missed: Vec::new(),
            unsent: vec![e.id],
            refused: false,
            budget: true,
            violation: false,
        };
        runner.toward(cut).await;
        let Some(Report::SessionEnd(last)) = finals.recv().await else {
            panic!("want the final row of the session");
        };
        let want = if forged { Status::NoCredit } else { Status::Ok };
        assert_eq!(
            (last.session, last.status, last.missing),
            (end.session, want, 0)
        );
        for a in read_actors(&runner.parts.actors).values() {
            a.stop(Stop::Removed);
        }
    }
}

// Property (#2046): a request of the sweep that breaks the 1% rule gives its relay the violation wait, as a session
// that breaks it does (docs/spec/collect.md#verification, #history-wait); the sweep has no session that could end
// `violation`. F covers all from 2023-10, so the plan asks nothing of it; its 10 events have `wanted` rows, which the
// sweep reads at the first plan step and asks of F in one request. Hostile: F sends each body twice, the second with
// an invalid signature. Source of truth: the bound of the rule (more than 1% and at least 10, written here), the table
// of docs/spec/collect.md#history-wait and the first wait of `core::retry::violation`, 15 min ± 20%.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sweep_violation_waits() {
    let db = TempDb::new().await;
    let (mut runner, mut reports, relay, corpus, _net) = forging_relay(&db, OCT_1).await;
    let ids: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    runner
        .parts
        .store
        .want(relay, std::time::SystemTime::now(), &ids)
        .await
        .unwrap();
    runner.step().await;
    assert!(runner.runs.is_empty(), "the plan gave F a session");
    let (fetched, rejected) = fetched_of(&mut reports, relay).await;
    let Toward::Fetched {
        session, violation, ..
    } = &fetched
    else {
        unreachable!()
    };
    assert_eq!(runner.sweep.sessions.get(&relay), Some(session));
    assert!(*violation);
    assert_eq!(rejected, BTreeMap::from([("bad_sig".to_owned(), 10)]));
    assert_eq!(violation_wait(&runner, relay), (false, false));
    runner.toward(fetched).await;
    assert_eq!(violation_wait(&runner, relay), (true, false));
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: a hold of the memory does not hide what stopped a session before it: F broke the 1% rule in one body request
// of its session, whose other request is still open when the hold comes. The session ends in the hold, `violation`, and
// F gets the violation wait. Race: the hold comes between the two requests. Source of truth:
// docs/spec/flow.md#history-memory ("The hold"), docs/spec/collect.md#sessions (the status `violation`), #history-wait
// and the first wait of `core::retry::violation`, 15 min ± 20%.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_keeps_a_violation() {
    let db = TempDb::new().await;
    let (mut runner, mut reports, relay, corpus, _net) = forging_relay(&db, NOV_1).await;
    let (stage, mut finals) = mpsc::channel(16);
    runner.parts.stage = stage;
    runner.step().await;
    let end = loop {
        match next_report(&mut reports).await {
            Report::SessionEnd(e) if e.method == Method::Neg => break e,
            _ => {}
        }
    };
    let wanted: Vec<EventId> = corpus.iter().map(|e| e.id).collect();
    let now = std::time::SystemTime::now();
    runner.parts.store.want(relay, now, &wanted).await.unwrap();
    let session = end.session;
    let set = u64::try_from(wanted.len()).unwrap();
    runner.parts.hub.wants(session, set, &wanted);
    runner.toward(Toward::End(end)).await;
    assert_eq!(runner.asked.len(), 1, "a body request in flight");
    runner.violated(session, relay);
    runner.give_up().await;
    void_rows_deleted(&mut runner, relay, session).await;
    let Some(Report::SessionEnd(last)) = finals.recv().await else {
        panic!("want the final row of the session");
    };
    assert_eq!((last.session, last.status), (session, Status::Violation));
    assert!(last.window.is_empty(), "a violation covers nothing");
    assert_eq!(violation_wait(&runner, relay), (true, false));
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}
