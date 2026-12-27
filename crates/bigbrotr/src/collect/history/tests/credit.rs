//! When the runner steps: at each `Setup::every`, and at once when history may start more than before
//! (docs/spec/flow.md#history-start). `every` is an hour here, longer than any wait of a test, so each step after the
//! first one is a step that the credit or `neg` gave.

use bigbrotr_net::actor::status::ReqFilter;

use super::asks::{covered_from, runner_alone, write_class};
use super::stages::summary;
use super::*;

const HOUR: Duration = Duration::from_secs(3_600);

/// A server with a paged and a NIP-77 relay, both with 5 events of 2023-11.
async fn paged_and_nip77() -> bigbrotr_replay::Handle {
    bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(5),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged, ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap()
}

// Property: a credit that comes after the first step starts history with no second step of `every`; so does the
// `may_start` that comes after it. A paged and a NIP-77 relay have one month left, 2023-11. The first step finds credit
// 0 and starts nothing. Restricted: the credit comes while `neg` stays `hold`, as with `wanted` above its bound after a
// start: the paged relay starts in the second step, the NIP-77 relay does not. It starts in the third, which `neg`
// gives. Both months end `ok`, with no other step. Source of truth: the plan steps, each one read of the plan's clock,
// and the sessions that the tap saw with the step of each; `sessions FINAL`; docs/spec/flow.md#history-start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starts_at_its_first_credit() {
    let db = TempDb::new().await;
    let net = paged_and_nip77().await;
    let relays = relays(&db, &net).await;
    let [paged, nip77] = [relays[0].0, relays[1].0];
    for (n, relay, class) in [(2, paged, Class::Paged), (3, nip77, Class::Nip77)] {
        write_class(&db, relay, class).await;
        covered_from(&db, n, relay, DEC_1).await;
    }
    let wiring = Wiring {
        every: HOUR,
        credit: 0,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let (tapped, steps, steer) = (
        Arc::clone(&role.tapped),
        Arc::clone(&role.steps),
        Arc::clone(&role.steer),
    );
    let opened = || tapped.lock().unwrap().opened.clone();
    let steps = || steps.load(Ordering::SeqCst);
    steer.credit(false, Some(governor::Neg::Hold));
    // The plan tells the tally the relays with work left after it read the credit.
    tokio::time::timeout(DEADLINE, async {
        while summary(&role).0 != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the first step did not read the plan");
    assert_eq!((steps(), opened()), (1, Vec::new()));

    steer.wanted.set(CREDIT);
    steer.credit(false, Some(governor::Neg::Hold));
    role.until("the paged relay starts", || async { !opened().is_empty() })
        .await;
    assert_eq!((steps(), opened()), (2, vec![(paged, 2)]));

    steer.credit(false, Some(governor::Neg::MayStart));
    role.until("November of both", || async {
        let w = written(&db).await;
        [paged, nip77]
            .iter()
            .all(|r| w.get(&r.0).is_some_and(|w| holds(w, NOV_1, DEC_1)))
    })
    .await;
    assert_eq!((steps(), opened()), (3, vec![(paged, 2), (nip77, 3)]));
    role.stop().await;
}

/// Gives `runner` an `every` of an hour and a plan's clock, at `START_S`, that sends each of its reads, one a step, on
/// `stepped`, and sets the credit in it: at the start of a step, before its reads.
fn credit_in_each_step(runner: &mut Runner, stepped: mpsc::UnboundedSender<()>) {
    let (neg, to_runner) = watch::channel(governor::State::START.neg);
    let wanted = Pool::new(0, CREDIT, 0).credit();
    let steer = Steer::new(
        runner.parts.credit.clone(),
        wanted.clone(),
        neg,
        Arc::clone(&runner.parts.actors),
        Shares::default(),
        config::COLD_PER_RELAY,
    );
    runner.parts.neg = to_runner;
    runner.setup.every = HOUR;
    runner.setup.clock = Arc::new(move || {
        wanted.set(CREDIT);
        steer.credit(false, None);
        let _ = stepped.send(());
        UNIX_EPOCH + Duration::from_secs(START_S)
    });
}

// Property: a credit that comes while a step runs is not lost: the runner steps again at once. Race: it comes at the
// start of the step, before its reads. Source of truth: the reads of the plan's clock, one a step, with `every` an
// hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credit_during_a_step_gives_the_next() {
    let db = TempDb::new().await;
    let net = paged_and_nip77().await;
    let (mut runner, _reports, _) = runner_alone(&db, &net, Some(NOV_1)).await;
    let (stepped, mut steps) = mpsc::unbounded_channel();
    credit_in_each_step(&mut runner, stepped);
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(runner.run(stopped, mpsc::unbounded_channel().1));
    for step in 1..=2 {
        tokio::time::timeout(DEADLINE, steps.recv())
            .await
            .unwrap_or_else(|_| panic!("no step {step}"))
            .unwrap();
    }
    stop.send(()).unwrap();
    runner.await.unwrap();
    assert!(steps.try_recv().is_err(), "a third step");
}

// Property: once the stop came the runner starts no step, also with a tick and a credit that came in the same moment: a
// step can load a window for minutes, and a clean stop has 30 s (docs/spec/collect.md#start-stop-crash). The runner
// looks at what is ready in a random order, so 20 runners meet the three at once. Source of truth: the reads of the
// plan's clock, one a step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_step_after_the_stop() {
    let db = TempDb::new().await;
    let net = paged_and_nip77().await;
    let steps = Arc::new(AtomicU64::new(0));
    for _ in 0..20 {
        let (mut runner, _reports, _) = runner_alone(&db, &net, Some(NOV_1)).await;
        let (neg, to_runner) = watch::channel(governor::Neg::Hold);
        runner.parts.neg = to_runner;
        neg.send_replace(governor::Neg::MayStart);
        let counted = Arc::clone(&steps);
        runner.setup.clock = Arc::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            SystemTime::now()
        });
        let (stop, stopped) = oneshot::channel();
        stop.send(()).unwrap();
        runner.run(stopped, mpsc::unbounded_channel().1).await;
    }
    assert_eq!(steps.load(Ordering::SeqCst), 0);
}

// Property: with `since = "none"` a credit gives no step, as history asks nothing: the runner keeps its `every`, and the
// class probe of a relay waits for it. The credit comes in the first step; then the results of 20 probes come, and the
// runner looks at what is ready in a random order, so with the last one in the record it passed the credit 20 times.
// Source of truth: the reads of the plan's clock, one a step, with `every` an hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_step_with_history_off() {
    let db = TempDb::new().await;
    let net = paged_and_nip77().await;
    let (mut runner, _reports, relays) = runner_alone(&db, &net, None).await;
    for &relay in &relays {
        write_class(&db, relay, Class::Paged).await;
    }
    let (stepped, mut steps) = mpsc::unbounded_channel();
    credit_in_each_step(&mut runner, stepped);
    let results = runner.probed_tx.clone();
    let (stop, stopped) = oneshot::channel();
    let runner = tokio::spawn(runner.run(stopped, mpsc::unbounded_channel().1));
    tokio::time::timeout(DEADLINE, steps.recv())
        .await
        .expect("no first step")
        .unwrap();
    for n in 1..=20 {
        let probe = bigbrotr_net::probe::Probe {
            filter: ReqFilter::All,
            class: Class::Paged,
            // The last result is the one that the record is read for.
            auth_required: n == 20,
            frame_limit: 4_096,
            broad_filters_refused: false,
        };
        let steps = Vec::new();
        results
            .send((relays[0], Some(Probed { probe, steps })))
            .unwrap();
    }
    tokio::time::timeout(DEADLINE, async {
        let relay = &relays[..1];
        while db.store().probes(relay).await.unwrap()[0]
            .probe
            .auth_required
            != Some(true)
        {}
    })
    .await
    .expect("the last result is not in the record");
    stop.send(()).unwrap();
    runner.await.unwrap();
    assert!(steps.try_recv().is_err(), "a second step");
}
