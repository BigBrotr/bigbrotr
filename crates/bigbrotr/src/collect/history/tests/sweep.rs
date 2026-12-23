//! The room of the sweep and the rows that leave `wanted` (docs/spec/collect.md#sweep), through the role: `wanted` and
//! the sightings are read with SQL of this test, the requests are those that the replay relays count.

use super::neg::{want_made_up, wanted_rows};
use super::*;

/// The plan clock moves only when the test moves it, and history asks nothing of its own: `since` is after the clock.
const NO_HISTORY: u64 = START_S + 200 * 86_400;

fn one_step() -> Wiring {
    Wiring {
        every: Duration::from_secs(86_400),
        ..Wiring::default()
    }
}

/// Paged replay relays with `corpus`, relay `i` with `hostile[i]`.
async fn paged(corpus: Vec<Event>, hostile: Vec<Option<Hostile>>) -> bigbrotr_replay::Handle {
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus,
        relays: hostile.len(),
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; hostile.len()],
        served_log: None,
    })
    .await
    .unwrap();
    for (i, mode) in hostile.into_iter().enumerate() {
        net.set_hostile(i, mode).unwrap();
    }
    net
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_relay_holds_only_its_own_room() {
    const EACH: usize = 3_000;
    for slow_rows in [0, 20_000] {
        let db = TempDb::new().await;
        let corpus = synthetic(2 * EACH);
        let net = paged(corpus.clone(), vec![Some(Hostile::NoEose), None, None]).await;
        let relays = relays(&db, &net).await;
        let slow = relays[0].0;
        want_made_up(&db, slow, slow_rows).await;
        for ((relay, _), events) in relays[1..].iter().zip(corpus.chunks(EACH)) {
            let ids: Vec<EventId> = events.iter().map(|e| e.id).collect();
            db.store().want(*relay, SystemTime::now(), &ids).await.unwrap();
        }
        let mut role = Role::start_with(&db, &relays, NO_HISTORY, one_step()).await;
        let t0 = std::time::Instant::now();
        let last = Mutex::new(String::new());
        role.until("no row of the two fast relays", || async {
            let left = [
                wanted_rows(&db, relays[0].0).await,
                wanted_rows(&db, relays[1].0).await,
                wanted_rows(&db, relays[2].0).await,
            ];
            let line = format!("{left:?}");
            if *last.lock().unwrap() != line {
                eprintln!("{:?} rows {line}", t0.elapsed());
                *last.lock().unwrap() = line;
            }
            left[1] + left[2] == 0
        })
        .await;
        assert_eq!(role.steps(), 1);
        assert_eq!(wanted_rows(&db, slow).await, slow_rows);
        eprintln!("{:?}", role.tapped.lock().unwrap().pages);
        role.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_leave_as_the_bodies_of_a_session_come() {
    const EVENTS: usize = 1_500;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: synthetic(EVENTS),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let a = relays[0].0;
    let wiring = Wiring {
        hold_from: vec![(a, Trigger::Fetched)],
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, NOV_1, wiring).await;
    let tapped = Arc::clone(&role.tapped);
    role.until("the end of the first body request held", || async {
        !tapped.lock().unwrap().held_from.is_empty()
    })
    .await;
    role.until("the rows of its bodies gone", || async {
        wanted_rows(&db, a).await == 1_000
    })
    .await;
    assert!(november_neg(&db, a).await.is_none());
    role.stop().await;
}
