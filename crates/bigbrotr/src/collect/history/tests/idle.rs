//! What history does between two steps of `every` (docs/spec/flow.md#history-start).

use super::asks::write_class;
use super::*;

const HOUR: Duration = Duration::from_secs(3_600);
/// 2023-05-01.
const MAY_1: u64 = 1_682_899_200;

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
