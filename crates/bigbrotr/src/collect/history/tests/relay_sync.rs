//! The windows that the operator asks with `relay sync` through the role (docs/spec/collect.md#relay-sync). The rows of
//! `job` and `sessions` are read with SQL of this file.

use bigbrotr_core::clock;
use bigbrotr_net::socks::Proxy;

use super::asks::{
    covered_by, next_report, runner_alone, runner_over, steps_on, whole_step, write_class,
};
use super::relays::set_state;
use super::*;

/// The row of `window` of `relay`, as the command queues it.
async fn queue(db: &TempDb, relay: RelayId, (t_from, t_to): (u64, u64)) -> i64 {
    let window = Window { t_from, t_to };
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    c.queue_sync(relay, window).await.unwrap().0
}

async fn state(db: &TempDb, id: i64) -> String {
    let sql = "SELECT state FROM job WHERE id = $1";
    db.postgres().query_one(sql, &[&id]).await.unwrap().get(0)
}

/// The closed history sessions of each relay, by id: method, status, asked window, covered window, and the note `sync`.
type Row = (u32, String, String, u64, u64, u64, bool);

async fn sessions(db: &TempDb) -> Vec<Row> {
    let sql = "SELECT relay, toString(method), toString(status), JSONExtractUInt(filter, 'since'), t_from, t_to, \
                 JSONExtractBool(filter, 'sync') \
               FROM sessions FINAL WHERE method IN ('req', 'neg') AND status != 'open' ORDER BY id";
    db.clickhouse().query(sql).fetch_all().await.unwrap()
}

async fn net(classes: Vec<ReplayClass>) -> bigbrotr_replay::Handle {
    hostile_net(Vec::new(), classes).await
}

/// The first relays of `classes` are `hostile`, in their order.
async fn hostile_net(hostile: Vec<Hostile>, classes: Vec<ReplayClass>) -> bigbrotr_replay::Handle {
    let corpus = synthetic_at(5, OCT_15).into_iter().chain(synthetic(5));
    bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.collect(),
        relays: classes.len() - hostile.len(),
        rate: Rate::off(),
        hostile,
        classes,
        served_log: None,
    })
    .await
    .unwrap()
}

fn nip77() -> ReplayClass {
    ReplayClass::Nip77(Nip77::default())
}

async fn all_end(role: &mut Role, db: &TempDb, ids: &[i64]) -> Vec<String> {
    role.until("the end of each row", || async {
        let sql = "SELECT count(*) FROM job WHERE id = ANY($1) AND ended IS NULL";
        let open: i64 = db.postgres().query_one(sql, &[&ids]).await.unwrap().get(0);
        open == 0
    })
    .await;
    let mut states = Vec::new();
    for id in ids {
        states.push(state(db, *id).await);
    }
    states
}

// relay_sync::job_runs_window. Property: with `since = "none"` a window of 2023-10 is asked by the class of each relay:
// one NIP-77 session, one paged walk, both `ok`, with every kind and the note `sync`, and the rows are `done`. A relay
// that closes in it and one of class `live` end the row `failed`, the second with no session. Nothing else is asked.
// Source of truth: docs/spec/collect.md#relay-sync; the five events of October that each relay holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn job_runs_window() {
    let db = TempDb::new().await;
    let net = net(vec![
        nip77(),
        ReplayClass::Paged,
        ReplayClass::Paged,
        ReplayClass::Paged,
    ])
    .await;
    let relays = relays(&db, &net).await;
    let [neg, paged, closes, live] = [0, 1, 2, 3].map(|i| relays[i].0);
    for (relay, class) in [
        (neg, Class::Nip77),
        (paged, Class::Paged),
        (closes, Class::Paged),
        (live, Class::Live),
    ] {
        write_class(&db, relay, class).await;
    }
    let mut ids = Vec::new();
    for relay in [neg, paged, closes, live] {
        ids.push(queue(&db, relay, (OCT_1, NOV_1)).await);
    }
    let wiring = Wiring {
        fail_walk: vec![(closes, Status::Interrupted)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NO_HISTORY, wiring).await;
    let ends = all_end(&mut role, &db, &ids).await;
    assert_eq!(ends, ["done", "done", "failed", "failed"]);
    role.stop().await;
    let sessions = sessions(&db).await;
    let of = |relay: RelayId| -> Vec<_> {
        let of = sessions.iter().filter(|s| s.0 == relay.0);
        of.map(|s| (s.1.as_str(), s.2.as_str(), s.3, s.4, s.5, s.6))
            .collect()
    };
    assert_eq!(of(neg), [("neg", "ok", OCT_1, OCT_1, NOV_1, true)]);
    assert_eq!(of(paged), [("req", "ok", OCT_1, OCT_1, NOV_1, true)]);
    assert_eq!(of(live), []);
    assert!(
        matches!(of(closes)[..], [("req", "interrupted", OCT_1, .., true)]),
        "{sessions:?}"
    );
    let october = hex_ids(&synthetic_at(5, OCT_15));
    for relay in [neg, paged] {
        assert_eq!(sighted(&db, relay).await, october);
    }
}

// Property: with `since = "none"` the plan runs for a window of the operator alone, and its relay is no more read for it
// than the others: collect says `not_asked` of each. Source of truth: docs/spec/api.md#history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_of_the_operator_alone_is_no_history() {
    let db = TempDb::new().await;
    let net = net(vec![ReplayClass::Paged, ReplayClass::Paged]).await;
    let (mut runner, _reports, relays) = runner_alone(&db, &net, None).await;
    for relay in &relays {
        write_class(&db, *relay, Class::Paged).await;
    }
    queue(&db, relays[0], (OCT_1, NOV_1)).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(64 << 20);
    whole_step(&mut runner).await;
    if runner.runs.is_empty() {
        whole_step(&mut runner).await;
    }
    let asked: Vec<RelayId> = runner.runs.values().map(|run| run.relay).collect();
    assert_eq!(asked, [relays[0]]);
    let said = runner.parts.board.history_of().clone();
    let none = relays.iter().map(|relay| (*relay, HistoryState::NotAsked));
    assert_eq!(said, none.collect());
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// relay_sync::job_waits. Property: at credit 0, and in a pause of its host, the row stays `queued` and nothing is asked;
// then its window comes before the other history of its relay, also one from before `since`, which history does not ask
// by itself, and the history of the relay still begins at the clock. Source of truth: docs/spec/collect.md#relay-sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn job_waits() {
    let db = TempDb::new().await;
    let net = net(vec![ReplayClass::Paged, nip77()]).await;
    let relays = relays(&db, &net).await;
    let [paged, neg] = [relays[0].0, relays[1].0];
    let mut ids = Vec::new();
    for (relay, class) in [(paged, Class::Paged), (neg, Class::Nip77)] {
        write_class(&db, relay, class).await;
        ids.push(queue(&db, relay, (OCT_1, NOV_1)).await);
    }
    let wiring = Wiring {
        credit: 0,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    steps_on(&mut role, 5).await;
    assert_eq!(
        [state(&db, ids[0]).await, state(&db, ids[1]).await],
        ["queued", "queued"]
    );
    let pause = Pause {
        until_ms: clock::now_ms() + 3_600_000,
        wait_s: 3_600,
    };
    role.table.pause(&relays[0].1, pause);
    role.credit.set(CREDIT);
    assert_eq!(all_end(&mut role, &db, &ids[1..]).await, ["done"]);
    assert_eq!(state(&db, ids[0]).await, "queued");
    role.stop().await;

    let mut role = Role::start_with(&db, &relays, NOV_1, Wiring::default()).await;
    assert_eq!(all_end(&mut role, &db, &ids[..1]).await, ["done"]);
    role.until("the history of both", || async {
        let w = written(&db).await;
        [paged, neg]
            .iter()
            .all(|r| w.get(&r.0).is_some_and(|w| holds(w, NOV_1, DEC_1 + 86_400)))
    })
    .await;
    role.stop().await;
    let sessions = sessions(&db).await;
    for relay in [paged, neg] {
        let of: Vec<_> = sessions
            .iter()
            .filter(|s| s.0 == relay.0)
            .map(|s| (s.4, s.5, s.6))
            .collect();
        assert_eq!(of[0], (OCT_1, NOV_1, true), "{sessions:?}");
        assert!(
            of[1..]
                .iter()
                .all(|(from, _, sync)| *from >= NOV_1 && !sync),
            "{sessions:?}"
        );
    }
}

// relay_sync::rows. Property: two windows of one relay are two rows and both run, the older row first; the same window
// twice is one row while it waits; a row of a relay that is `blocked` now ends `failed`, and nothing asks that relay.
// Source of truth: docs/spec/collect.md#relay-sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows() {
    let db = TempDb::new().await;
    let net = net(vec![nip77(), ReplayClass::Paged]).await;
    let relays = relays(&db, &net).await;
    let [neg, blocked] = [relays[0].0, relays[1].0];
    write_class(&db, neg, Class::Nip77).await;
    write_class(&db, blocked, Class::Paged).await;
    let older = queue(&db, neg, (OCT_1, NOV_1)).await;
    let newer = queue(&db, neg, (NOV_1, DEC_1)).await;
    assert_eq!(queue(&db, neg, (OCT_1, NOV_1)).await, older);
    let of_blocked = queue(&db, blocked, (OCT_1, NOV_1)).await;
    assert_eq!(BTreeSet::from([older, newer, of_blocked]).len(), 3);
    set_state(&db, blocked, "blocked").await;
    let wiring = Wiring {
        runner_starts: true,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NO_HISTORY, wiring).await;
    let ends = all_end(&mut role, &db, &[older, newer, of_blocked]).await;
    assert_eq!(ends, ["done", "done", "failed"]);
    // Once it ended, the same window is a new row.
    assert!(queue(&db, neg, (OCT_1, NOV_1)).await > of_blocked);
    role.stop().await;
    let asked: Vec<_> = sessions(&db)
        .await
        .iter()
        .map(|s| (s.0, s.4, s.5))
        .take(2)
        .collect();
    assert_eq!(asked, [(neg.0, OCT_1, NOV_1), (neg.0, NOV_1, DEC_1)]);
    assert!(net.counters(1).reqs.is_empty());
}

// relay_sync::stop_runs_again. Property: a clean stop in the session of a window leaves its row `running`, and the next
// start of collect asks the window again and ends it `done`. Source of truth: docs/spec/collect.md#relay-sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_runs_again() {
    let db = TempDb::new().await;
    let net = net(vec![nip77()]).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Nip77).await;
    let id = queue(&db, relay, (OCT_1, NOV_1)).await;
    let wiring = Wiring {
        hold_from: vec![(relay, Trigger::Need)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NO_HISTORY, wiring).await;
    let held = Arc::clone(&role.tapped);
    role.until("the need list of the window", || async {
        !held.lock().unwrap().held_from.is_empty()
    })
    .await;
    assert_eq!(state(&db, id).await, "running");
    role.stop().await;
    assert_eq!(state(&db, id).await, "running");
    let mut role = Role::start(&db, &relays, NO_HISTORY).await;
    assert_eq!(all_end(&mut role, &db, &[id]).await, ["done"]);
    role.stop().await;
    assert_eq!(sighted(&db, relay).await, hex_ids(&synthetic_at(5, OCT_15)));
}

/// A runner with one relay behind a proxy that is down, the row of its window 2023-11, and the end of the first session of
/// that row, which got nothing.
async fn cut_by_us(db: &TempDb, class: Class) -> (Runner, i64, SessionEnd) {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = canonical(&format!("ws://{}d.onion:{port}", "c".repeat(55))).unwrap();
    let relay = db.store().relay_id(&url, "operator").await.unwrap();
    let proxy = Proxy::parse(&format!("socks5h://127.0.0.1:{port}")).unwrap();
    let guard = Guard::default().with_tor(proxy);
    let (mut runner, mut reports) = runner_over(db, &[(relay, url)], None, guard, None).await;
    runner.now = UNIX_EPOCH + Duration::from_secs(START_S);
    runner.parts.credit.set(64 << 20);
    let id = queue(db, relay, (NOV_1, DEC_1)).await;
    runner.syncs().await;
    let window = Window {
        t_from: NOV_1,
        t_to: DEC_1,
    };
    let method = match class {
        Class::Nip77 => Method::Neg,
        _ => Method::Req,
    };
    let asks = read_actors(&runner.parts.actors)[&relay].asks();
    let local = (class == Class::Nip77).then(|| (Vec::new(), asks));
    let (of, charge) = ((class, class, Part::Sync(id)), Charge::default());
    assert!(
        runner
            .launch(relay, (window, window), of, local, charge, None)
            .await
    );
    let end = loop {
        if let Report::SessionEnd(e) = next_report(&mut reports).await
            && (e.relay, e.method) == (relay, method)
        {
            break e;
        }
    };
    assert_eq!(
        (end.status, end.window.is_empty()),
        (Status::Interrupted, true)
    );
    (runner, id, end)
}

/// The record has the row of each session of `runner` that ended.
fn stored(runner: &mut Runner) {
    let closed = runner.sent.values().cloned().collect();
    runner.acknowledged(Acked {
        closed,
        ..Acked::default()
    });
}

// Property: a session that a fault of this installation cut leaves the row of its window `running`, whether it had covered
// a part of the window or nothing; what it covered is not asked again. Source of truth: docs/spec/collect.md#relay-sync,
// "Its end": a fault of this installation does not end the row, and the next session goes on below what is covered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fault_of_this_installation_ends_no_row() {
    let db = TempDb::new().await;
    for covered_from in [DEC_1, DEC_1 - 5 * 86_400] {
        let (mut runner, id, mut end) = cut_by_us(&db, Class::Paged).await;
        let relay = end.relay;
        assert!(runner.own_fault(relay));
        end.asked = true;
        end.window = Window {
            t_from: covered_from,
            t_to: DEC_1,
        };
        runner.ended(end, false).await;
        assert_eq!(state(&db, id).await, "running", "{covered_from}");
        let left = Window {
            t_from: NOV_1,
            t_to: covered_from,
        };
        assert_eq!(runner.syncs.turns(), [(relay, (id, left))].into());
        runner.syncs.fail(|_| true);
        stored(&mut runner);
        runner.end_syncs().await;
        for a in read_actors(&runner.parts.actors).values() {
            a.stop(Stop::Removed);
        }
    }
}

// Property: a NIP-77 range of two months that the relay refuses for a login says nothing of its months: the row waits for
// no probe, and the newest month is asked next. A refusal of one month waits. Source of truth:
// docs/spec/collect.md#ranges ("A failure says nothing of the relay") and #relay-sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_range_of_months_waits_for_no_probe() {
    let db = TempDb::new().await;
    for (from, waits) in [(OCT_1, false), (NOV_1, true)] {
        let (mut runner, id, mut end) = cut_by_us(&db, Class::Nip77).await;
        let relay = end.relay;
        runner.runs.get_mut(&end.session).unwrap().range.t_from = from;
        (end.asked_from, end.asked, end.status) = (from, true, Status::RefusedAuth);
        runner.ended(end, false).await;
        assert_eq!(state(&db, id).await, "running");
        assert!(runner.syncs.is_refused(id, crate::date::unix_s(runner.now)));
        assert_eq!(runner.logins.contains_key(&relay), waits, "from {from}");
        runner.syncs.fail(|_| true);
        stored(&mut runner);
        runner.end_syncs().await;
        for a in read_actors(&runner.parts.actors).values() {
            a.stop(Stop::Removed);
        }
    }
}

// Property: a window that the operator asked is no audit pass of its months: only an audit writes what a relay lost, so a
// month that is asked again each week would never be audited. Source of truth: docs/spec/collect.md#audit-schedule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_of_the_operator_is_no_audit() {
    let db = TempDb::new().await;
    let (mut runner, _, mut end) = cut_by_us(&db, Class::Nip77).await;
    let relay = end.relay;
    runner.audits = Some(AuditPlan {
        of_relay: HashMap::new(),
        pruned: HashSet::new(),
        read: START_S,
    });
    end.status = Status::Ok;
    end.window = Window {
        t_from: NOV_1,
        t_to: DEC_1,
    };
    runner.ended(end, false).await;
    let plan = runner.audits.take().unwrap();
    assert!(!plan.of_relay.contains_key(&relay));
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: a window says `done` once the record has the row of its last session, and `running` until then: a kill in
// between loses that row, and the next start of collect asks the window again. Source of truth: the order of the two
// writes, held here by the test: the end of the session, then its acknowledged epoch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_is_done_when_the_record_has_it() {
    let db = TempDb::new().await;
    let (mut runner, id, mut end) = cut_by_us(&db, Class::Nip77).await;
    end.status = Status::Ok;
    end.window = Window {
        t_from: NOV_1,
        t_to: DEC_1,
    };
    runner.ended(end, false).await;
    runner.end_syncs().await;
    assert_eq!(state(&db, id).await, "running");
    stored(&mut runner);
    runner.end_syncs().await;
    assert_eq!(state(&db, id).await, "done");
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: a relay whose revisit of the recent window is due gets it before the window that the operator asks: a row can
// take days, and a later revisit asks the last 48 h alone, so on a relay with no live socket nobody would read what came
// before. Then comes the window. Source of truth: docs/spec/collect.md#hourly-window and #relay-sync; the history of two
// days ago, from which the next revisit is due.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_recent_window_comes_first() {
    let db = TempDb::new().await;
    let net = net(vec![nip77()]).await;
    let (mut runner, mut reports, relays) = runner_alone(&db, &net, Some(NOV_1)).await;
    let relay = relays[0];
    write_class(&db, relay, Class::Nip77).await;
    let walked = START_S - 2 * 86_400;
    covered_by(
        &db,
        1,
        relay,
        &[(NOV_1, walked)],
        (walked, SessionMethod::Req),
    )
    .await;
    let id = queue(&db, relay, (OCT_1, NOV_1)).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(64 << 20);
    let runs = |runner: &Runner| -> Vec<_> {
        let runs = runner.runs.values();
        runs.map(|r| (r.revisit.is_some(), r.part)).collect()
    };
    whole_step(&mut runner).await;
    if runner.runs.is_empty() {
        whole_step(&mut runner).await;
    }
    assert_eq!(runs(&runner), [(true, Part::Every)]);
    let end = loop {
        if let Report::SessionEnd(e) = next_report(&mut reports).await
            && e.method == Method::Neg
        {
            break e;
        }
    };
    runner.ended(end, false).await;
    whole_step(&mut runner).await;
    assert_eq!(runs(&runner), [(false, Part::Sync(id))]);
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

// Property: a relay whose history is done and whose last revisit took two hours, so that the next hourly one is due at its
// end, gives the window of the operator its turn first; else revisit follows revisit and the row waits without end. Source
// of truth: docs/spec/collect.md#scheduler ("Revisits and audit": after a revisit history has its turn) and #relay-sync.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_revisits_leave_the_window_its_turn() {
    let db = TempDb::new().await;
    let net = net(vec![nip77()]).await;
    let (mut runner, _reports, relays) = runner_alone(&db, &net, Some(NOV_1)).await;
    let relay = relays[0];
    write_class(&db, relay, Class::Nip77).await;
    let began = START_S - 7_200;
    let top = began - 600;
    let done = (top, SessionMethod::Req);
    covered_by(&db, 1, relay, &[(NOV_1, top)], done).await;
    let id = queue(&db, relay, (OCT_1, NOV_1)).await;
    runner.setup.clock = Arc::new(|| UNIX_EPOCH + Duration::from_secs(START_S));
    runner.parts.credit.set(64 << 20);
    let asked = Window {
        t_from: top - 48 * 3_600,
        t_to: top,
    };
    let last = Revisited {
        status: Status::Ok,
        asked,
        written: asked,
        started: began,
        ended: START_S,
    };
    runner.revisited = Some(BTreeMap::from([(relay, last)]));
    whole_step(&mut runner).await;
    if runner.runs.is_empty() {
        whole_step(&mut runner).await;
    }
    let runs = runner.runs.values();
    let runs: Vec<_> = runs.map(|r| (r.revisit.is_some(), r.part)).collect();
    assert_eq!(runs, [(false, Part::Sync(id))]);
    for a in read_actors(&runner.parts.actors).values() {
        a.stop(Stop::Removed);
    }
}

/// The steps of the plan of a day, and one more.
const DAY: u64 = 86_400 / STEP_S + 1;

// Property: a relay that answers `rate-limited:` to every request ends the row of its window `failed` once two days are
// over, and not before; the row says so with our word, and nothing of the text of the relay. Source of truth:
// docs/spec/collect.md#relay-sync; `RateLimited` of the replay relay with no request allowed; the steps of the plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_always_refuses_ends_the_row() {
    let db = TempDb::new().await;
    let refuses = Hostile::Refuse(bigbrotr_replay::Refusal::RateLimited { per_minute: 0 });
    let net = hostile_net(vec![refuses], vec![ReplayClass::Paged]).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Paged).await;
    let id = queue(&db, relay, (OCT_1, NOV_1)).await;
    let mut role = Role::start_with(&db, &relays, NO_HISTORY, super::audit::on_the_plan()).await;
    role.until("a refusal", || async { !sessions(&db).await.is_empty() })
        .await;
    let first = role.steps();
    role.skip(DAY);
    let refused = sessions(&db).await.len();
    role.until("two refusals more", || async {
        sessions(&db).await.len() > refused + 1
    })
    .await;
    let early = state(&db, id).await;
    assert!(early != "failed" || role.steps() >= first + 2 * (DAY - 1));
    role.skip(DAY);
    assert_eq!(all_end(&mut role, &db, &[id]).await, ["failed"]);
    role.stop().await;
    let sql = "SELECT checkpoint::text FROM job WHERE id = $1";
    let said: String = db.postgres().query_one(sql, &[&id]).await.unwrap().get(0);
    assert_eq!(said, r#"{"status": "refused"}"#);
    let all = sessions(&db).await;
    assert!(
        all.iter().all(|s| s.2 == "refused" && s.4 == s.5),
        "{all:?}"
    );
}

// Property: the row of a relay of class `nip77` that takes NIP-77 only behind a login from now on, and serves every `REQ`,
// waits for the next probe of the relay with no session more; then its window is walked by pages, and the row is `done`.
// Source of truth: docs/spec/collect.md#relay-sync; `AuthNeg` of the replay relay; the five events of October.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_row_waits_for_the_probe() {
    let db = TempDb::new().await;
    let net = hostile_net(vec![Hostile::AuthNeg], vec![nip77()]).await;
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Nip77).await;
    let id = queue(&db, relay, (OCT_1, NOV_1)).await;
    let mut role = Role::start_with(&db, &relays, NO_HISTORY, super::audit::on_the_plan()).await;
    let of_row = async || -> Vec<(String, String, u64, u64)> {
        let all = sessions(&db).await.into_iter().filter(|s| s.6);
        all.map(|s| (s.1, s.2, s.4, s.5)).collect()
    };
    role.until("the session that asks for a login", || async {
        !of_row().await.is_empty()
    })
    .await;
    steps_on(&mut role, 5).await;
    assert_eq!(state(&db, id).await, "running");
    role.skip(DAY);
    assert_eq!(all_end(&mut role, &db, &[id]).await, ["done"]);
    role.stop().await;
    let said =
        |method: &str, status: &str, from, to| (method.to_owned(), status.to_owned(), from, to);
    let want = [
        said("neg", "refused_auth", NOV_1, NOV_1),
        said("req", "ok", OCT_1, NOV_1),
    ];
    assert_eq!(of_row().await, want);
    assert_eq!(sighted(&db, relay).await, hex_ids(&synthetic_at(5, OCT_15)));
}
