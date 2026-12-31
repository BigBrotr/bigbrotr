//! What history does between two steps of `every` (docs/spec/flow.md#history-start).

use super::asks::{next_report, runner_alone, write_class};
use super::*;

const HOUR: Duration = Duration::from_secs(3_600);
/// 2023-05-01.
const MAY_1: u64 = 1_682_899_200;
/// The steps of the plan of a day, and one more.
const DAY: u64 = 86_400 / STEP_S + 1;

// plan::no_idle_while_work. Property: a relay whose session ended goes on at once, not at the next step: with a step only
// every hour a paged and a NIP-77 relay give the seven months from 2023-05 to the start, each in sessions of its own
// range, one after the other. Source of truth: `sessions FINAL`, the windows that both have written; the step, which
// does not come again in the time of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_idle_while_work() {
    let db = TempDb::new().await;
    let notes =
        (0..7).map(|m| bigbrotr_replay::fixtures::sized_at(400, MAY_1 + 86_400 + m * 30 * 86_400));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: notes.collect(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let [paged, nip77] = [relays[0].0, relays[1].0];
    for (relay, class) in [(paged, Class::Paged), (nip77, Class::Nip77)] {
        write_class(&db, relay, class).await;
    }
    let wiring = Wiring {
        every: HOUR,
        again: Some(Duration::from_millis(5)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, MAY_1, wiring).await;
    role.until("every month of both", || async {
        let w = written(&db).await;
        [paged, nip77]
            .iter()
            .all(|r| w.get(&r.0).is_some_and(|w| holds(w, MAY_1, DEC_1)))
    })
    .await;
    let opened = role.tapped.lock().unwrap().opened.clone();
    for relay in [paged, nip77] {
        let sessions = opened.iter().filter(|(r, _)| *r == relay).count();
        assert!(sessions > 1, "{opened:?}");
    }
    role.stop().await;
}

// Property: a relay with no class yet is asked as soon as its probe gave one: with a step only every hour, the first step
// probes a new paged relay and its history of two months comes. Source of truth: `sessions FINAL`, the windows that it has
// written; the step, which does not come again in the time of the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probed_relay_starts_at_once() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(5),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    let wiring = Wiring {
        every: HOUR,
        again: Some(Duration::from_millis(5)),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, OCT_1, wiring).await;
    role.until("both months of a relay that was new", || async {
        let w = written(&db).await;
        w.get(&relay.0).is_some_and(|w| holds(w, OCT_1, DEC_1))
    })
    .await;
    role.stop().await;
}

// Property: a relay that refuses gets no session for it: while another relay gives its seven months, and the plan runs
// again after each of its sessions, a paged and a NIP-77 relay that ask for a login are asked their newest month once,
// and that session ends `refused_auth`. Source of truth: the sessions that the actors opened, in their order;
// `AuthReadOwn` of the replay relay, which serves no `REQ` and no `NEG-OPEN` before an `AUTH`;
// docs/spec/collect.md#history-asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_gives_no_session() {
    let db = TempDb::new().await;
    let notes =
        (0..7).map(|m| bigbrotr_replay::fixtures::sized_at(400, MAY_1 + 86_400 + m * 30 * 86_400));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: notes.collect(),
        relays: 1,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthReadOwn; 2],
        classes: vec![
            ReplayClass::Paged,
            ReplayClass::Paged,
            ReplayClass::Nip77(Nip77::default()),
        ],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let classes = [Class::Paged, Class::Paged, Class::Nip77];
    for ((relay, _), class) in relays.iter().zip(classes) {
        write_class(&db, *relay, class).await;
    }
    let wiring = Wiring {
        every: HOUR,
        again: Some(Duration::from_millis(5)),
        ..Wiring::default()
    };
    let gives = relays[0].0;
    let mut role = Role::start_with(&db, &relays, MAY_1, wiring).await;
    role.until("every month of the relay that gives them", || async {
        let w = written(&db).await;
        w.get(&gives.0).is_some_and(|w| holds(w, MAY_1, DEC_1))
    })
    .await;
    let opened = role.tapped.lock().unwrap().opened.clone();
    let of = |relay| opened.iter().filter(move |(r, _)| *r == relay);
    // The plan ran again after the refusals.
    assert!(of(gives).any(|(_, plan)| *plan > 2), "{opened:?}");
    role.stop().await;
    for (relay, _) in &relays[1..] {
        let ends = ends_of_history(&db, *relay).await;
        assert_eq!(ends, ["refused_auth"], "{relay:?}");
    }
}

/// How the sessions of the history of `relay` ended, in order of id. Its revisits are none of them: on a slow host the plan
/// takes the steps of an hour, and the hourly one of a NIP-77 relay is due.
async fn ends_of_history(db: &TempDb, relay: RelayId) -> Vec<String> {
    let sql = "SELECT toString(status) FROM sessions FINAL WHERE relay = ? AND method != 'live' \
               AND NOT JSONExtractBool(filter, 'revisit') ORDER BY id";
    let ends = db.clickhouse().query(sql).bind(relay.0).fetch_all().await;
    ends.unwrap()
}

// Property: a relay of class `nip77` that takes a NIP-77 session only behind a login from now on, and still serves every
// `REQ`, gives its history by pages before the week of its last probe is over: one session ends `refused_auth`, and a new
// probe finds the class `paged`. Source of truth: `AuthNeg` of the replay relay; the windows of `sessions FINAL`;
// docs/spec/collect.md#auth.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_closes_nip77_alone_is_probed() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthNeg],
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Nip77).await;
    let mut role = Role::start_with(&db, &relays, OCT_1, super::audit::on_the_plan()).await;
    role.until("the session that asks for a login", || async {
        let rows = super::asks::rows(&db, relay).await;
        rows.iter().any(|r| r.1 == "refused_auth")
    })
    .await;
    // A day of the plan.
    role.skip(DAY);
    role.until("the two months by pages", || async {
        let w = written(&db).await;
        w.get(&relay.0).is_some_and(|w| holds(w, OCT_1, DEC_1))
    })
    .await;
    assert!(role.steps() < 6 * DAY, "{}", role.steps());
    role.stop().await;
    let ends = ends_of_history(&db, relay).await;
    let refused = ends.iter().filter(|s| *s == "refused_auth").count();
    assert_eq!((ends[0].as_str(), refused), ("refused_auth", 1), "{ends:?}");
}

// Property: a relay of class `nip77` whose history is done, so that revisits and audits alone ask it, and that takes a
// NIP-77 session only behind a login from now on, is probed a day after its last probe too, and then its recent window is
// walked by pages, not a week later. Source of truth: `AuthNeg` of the replay relay, which serves every `REQ`; the sessions
// of the record; docs/spec/collect.md#class.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_closes_nip77_to_revisits_is_probed() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month(),
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::AuthNeg],
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let relay = relays[0].0;
    write_class(&db, relay, Class::Nip77).await;
    let done = (START_S, SessionMethod::Req);
    super::asks::covered_by(&db, 1, relay, &[(OCT_1, START_S)], done).await;
    let mut role = Role::start_with(&db, &relays, OCT_1, super::audit::on_the_plan()).await;
    role.until("the session that asks for a login", || async {
        let rows = super::asks::rows(&db, relay).await;
        rows.iter().any(|r| r.1 == "refused_auth")
    })
    .await;
    // A day of the plan.
    role.skip(DAY);
    role.until("the recent window by pages", || async {
        let rows = super::asks::rows(&db, relay).await;
        // The row written by hand ends at the start.
        let mut after = rows.iter().filter(|r| r.3 > START_S);
        after.any(|r| (&*r.0, &*r.1) == ("req", "ok"))
    })
    .await;
    assert!(role.steps() < 6 * DAY, "{}", role.steps());
    role.stop().await;
    let rows = super::asks::rows(&db, relay).await;
    let by_neg = rows.iter().filter(|r| r.0 == "neg");
    assert!(by_neg.clone().count() > 0 && by_neg.clone().all(|r| r.1 == "refused_auth"));
    // The row written by hand: history itself asked nothing.
    assert_eq!(ends_of_history(&db, relay).await, ["ok"]);
}

/// The one relay of `net` and the runner of `runner_alone` as in the role, on a plan clock of the test at `START_S`, with
/// its class written.
async fn runner_of(
    db: &TempDb,
    net: &bigbrotr_replay::Handle,
    class: Class,
) -> (Runner, mpsc::Receiver<Report>, Vec<RelayId>, Arc<AtomicU64>) {
    let (mut runner, reports, relays) = runner_alone(db, net, Some(OCT_1)).await;
    for relay in &relays {
        write_class(db, *relay, class).await;
    }
    let clock = Arc::new(AtomicU64::new(START_S));
    runner.setup.clock = {
        let clock = Arc::clone(&clock);
        Arc::new(move || UNIX_EPOCH + Duration::from_secs(clock.load(Ordering::SeqCst)))
    };
    runner.setup.every = READ_EVERY;
    runner.setup.again = Some(AGAIN);
    runner.parts.credit.set(CREDIT);
    (runner, reports, relays, clock)
}

/// The plan alone, `at` seconds after the first step, as the loop of the runner runs it.
async fn plan_at(runner: &mut Runner, clock: &AtomicU64, at: u64) {
    clock.store(START_S + at, Ordering::SeqCst);
    runner.now = (runner.setup.clock)();
    runner.plan_again().await;
}

/// The walk of `relay` that runs goes on to its end, which the runner gets. `unread`: the ids of its check are not read,
/// as `Checker::run` says it.
async fn walked(
    runner: &mut Runner,
    reports: &mut mpsc::Receiver<Report>,
    relay: RelayId,
    unread: bool,
) {
    let end = loop {
        match next_report(reports).await {
            Report::Checkpoint {
                session, stretch, ..
            } => {
                if unread {
                    let top = stretch.t_to;
                    runner.parts.hub.unproved(session, top);
                }
                read_actors(&runner.parts.actors)[&relay].check(session, Vec::new());
            }
            Report::SessionEnd(e) if runner.runs.contains_key(&e.session) => break Box::new(e),
            _ => {}
        }
    };
    let unserved = false;
    runner.toward(Toward::End { end, unserved }).await;
}

/// A server of `n` relays of `class` with 5 events of 2023-10 to 2023-11.
async fn served_by(n: usize, class: ReplayClass) -> bigbrotr_replay::Handle {
    bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(5),
        relays: n,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![class; n],
        served_log: None,
    })
    .await
    .unwrap()
}

// Property: a session that covers nothing because our own store did not give what it needs starts again 30 s later and
// not each second, though no failure of the relay is counted: a walk whose check had no ids, and a NIP-77 session with no
// local set. Restricted: the relays answer everything. Source of truth: docs/spec/flow.md#history-start, the seconds by
// hand; the runs of the runner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_of_ours_that_fails_waits_for_a_step() {
    let db = TempDb::new().await;
    let net = served_by(1, ReplayClass::Paged).await;
    let (mut runner, mut reports, relays, clock) = runner_of(&db, &net, Class::Paged).await;
    let relay = relays[0];
    runner.step().await;
    // The top is the clock until the relay has answered.
    let from = |r: &Runner| -> Vec<u64> { r.runs.values().map(|r| r.range.t_from).collect() };
    let first = from(&runner);
    assert_eq!(first.len(), 1);
    walked(&mut runner, &mut reports, relay, true).await;
    for at in [1, 29] {
        plan_at(&mut runner, &clock, at).await;
        assert!(runner.runs.is_empty(), "asked again after {at} s");
    }
    assert_eq!(runner.ladder.failures(relay), 0);
    plan_at(&mut runner, &clock, 30).await;
    assert_eq!(from(&runner), first);

    let db = TempDb::new().await;
    let net = served_by(1, ReplayClass::Nip77(Nip77::default())).await;
    let (mut runner, _reports, relays, clock) = runner_of(&db, &net, Class::Nip77).await;
    runner.step().await;
    let (relay, coming, _, charge) = runner.ready_rx.recv().await.unwrap();
    assert_eq!(relay, relays[0]);
    assert!(!runner.prepared(relay, coming, Ready::Nothing, charge).await);
    for at in [1, 29] {
        plan_at(&mut runner, &clock, at).await;
        assert!(runner.coming.is_empty(), "read again after {at} s");
    }
    plan_at(&mut runner, &clock, 30).await;
    assert!(runner.coming.contains_key(&relay));
}

// Property: with every place of the history pool in use, a relay that waits for its probe gets the first place that a
// session gives back, before the next range of the relay that had it: else the plans between two steps take each place,
// and the probe of a new relay finds one only when a session ends right before a step. Source of truth:
// docs/spec/flow.md#history-start; a pool of one place, by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_probe_goes_before_the_next_range() {
    let db = TempDb::new().await;
    let net = served_by(2, ReplayClass::Paged).await;
    let (mut runner, mut reports, relays, clock) = runner_of(&db, &net, Class::Paged).await;
    let [old, new] = [relays[0], relays[1]];
    runner.parts.follow = Sockets {
        live: 1_000,
        history: 1,
    }
    .follow();
    runner.step().await;
    assert!(runner.runs.len() == 1 && runner.runs.values().all(|r| r.relay == old));
    // The relay is due for a probe, as one with no class is.
    runner.neg_errors.insert(new, NEG_ERRORS);
    runner.step().await;
    assert!(runner.probing.is_empty(), "no place is free");
    walked(&mut runner, &mut reports, old, false).await;
    plan_at(&mut runner, &clock, 1).await;
    assert_eq!(runner.probing, HashSet::from([new]));
    assert!(runner.runs.is_empty());
}

// Property: a relay of class `nip77` whose last probe is over a day old and that asked for a login is probed an hour after
// it asked first, not at once: a refusal of some minutes would give it the class `paged` or `live` for a week. Source of
// truth: docs/spec/collect.md#class, the times by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_refusal_gives_no_probe() {
    let db = TempDb::new().await;
    let net = served_by(1, ReplayClass::Nip77(Nip77::default())).await;
    let (mut runner, _reports, relays, clock) = runner_of(&db, &net, Class::Nip77).await;
    let two_days_ago = START_S - 2 * 86_400;
    super::asks::write_class_at(&db, relays[0], Class::Nip77, two_days_ago).await;
    // At credit 0 each relay that is due waits for its probe.
    runner.parts.credit.set(0);
    runner.logins.insert(relays[0], START_S);
    for (at, due) in [(3_599, 0), (3_600, 1)] {
        clock.store(START_S + at, Ordering::SeqCst);
        runner.step().await;
        assert_eq!(runner.unprobed.len(), due, "{at} s after the refusal");
    }
}
