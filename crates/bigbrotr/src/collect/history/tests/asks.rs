//! What history asks a relay through the role (docs/spec/collect.md#history-asks, #recovery-windows): no window at or
//! below one that its relay refused until the next probe, a window refused for its size by paged `REQ`, and the asked
//! window of each live recovery. The record is read with the SQL of this file, the requests from the request log of
//! each replay relay.

use super::*;

/// The class of `relay`, probed at the plan's first instant with page 500 and no flag, so the role does not probe it.
async fn write_class(db: &TempDb, relay: RelayId, class: Class) {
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
async fn rows(db: &TempDb, relay: RelayId) -> Vec<(String, String, u64, u64)> {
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

/// Waits until the role has run `n` more steps of the plan.
async fn steps_on(role: &mut Role, n: u64) {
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

    let mut role = Role::start(&db, &relays, 0).await;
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

    let mut role = Role::start(&db, &relays, 0).await;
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
    let events: Vec<Event> = synthetic_at(10, START_S - 60)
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
    let rows = rows(&db, relay).await;
    let top = rows[0].3;
    assert!(top >= START_S, "{rows:?}");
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
