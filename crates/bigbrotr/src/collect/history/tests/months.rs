//! The months of history open at once (docs/spec/collect.md#scheduler, rule 2).

use super::asks::{covered_from, steps_on, write_class};
use super::*;

// history::four_months_open. Property: history opens 4 months below the previous one at once, and a fifth only after
// one of them closed. Four slow paged relays are each inside one month, 2023-10 to 2023-07: the tap holds each from the
// spot check of its walk on, so its session never ends and its month stays open. A fifth paged relay, which has history
// in these months and in 2023-06, gets a closed session in each of the 4 while all 4 are open, joining their windows,
// and none in 2023-06 over 5 more plan steps. The session of the relay in 2023-08 then ends: its window closes, and
// 2023-06 opens beside the other three, still held. Hostile: the slow relays. Race: the fifth relay asks a month in the
// step in which none may open. Sources of truth: `sessions FINAL`; the hot months that the runner gives the chain; the
// calendar by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_months_open() {
    const FREED: usize = 2;
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month(),
        relays: 5,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 5],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    let slow: Vec<RelayId> = relays[..4].iter().map(|(r, _)| *r).collect();
    let fast = relays[4].0;
    asks_one_month_each(&db, &slow, Class::Paged).await;
    write_class(&db, fast, Class::Paged).await;
    covered_from(&db, 5, fast, NOV_1).await;
    let wiring = Wiring {
        hold_from: slow
            .iter()
            .zip(HISTORY)
            .map(|(&relay, start)| (relay, Trigger::Check(start + 86_400)))
            .collect(),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, HISTORY[4], wiring).await;
    let (seen, watcher) = role.hot_months();

    let months_of = |w: &BTreeMap<u32, Vec<(u64, u64)>>, relay: RelayId| -> Vec<u64> {
        let of_history = w.get(&relay.0).into_iter().flatten();
        of_history
            .filter(|(from, to)| *from < NOV_1 && *to <= NOV_1)
            .map(|(from, _)| *from)
            .collect()
    };
    let newest_first = |mut months: Vec<u64>| {
        months.sort_unstable_by(|a, b| b.cmp(a));
        months
    };
    role.until("a session in each of the newest 4 months", || async {
        newest_first(months_of(&written(&db).await, fast)) == HISTORY[..4]
    })
    .await;
    steps_on(&mut role, 5).await;
    let rows = written(&db).await;
    assert_eq!(newest_first(months_of(&rows, fast)), HISTORY[..4]);
    for relay in &slow {
        assert!(months_of(&rows, *relay).is_empty(), "{relay:?} is not held");
    }
    let Hot::History(open) = role.hot.borrow().clone() else {
        panic!("the runner gives months");
    };
    assert_eq!(open, BTreeSet::from_iter(MONTHS[..4].iter().copied()));
    assert!(
        seen.lock().unwrap().iter().all(|m| m.is_subset(&open)),
        "{seen:?}"
    );

    role.release(slow[FREED]);
    role.until("a session in the fifth month", || async {
        newest_first(months_of(&written(&db).await, fast)) == HISTORY
    })
    .await;
    let seen = seen.lock().unwrap().clone();
    let fifth = seen.iter().find(|m| m.contains(&MONTHS[4])).unwrap();
    let mut beside = BTreeSet::from(MONTHS);
    beside.remove(&MONTHS[FREED]);
    assert_eq!(*fifth, beside, "{seen:?}");
    assert!(seen.iter().all(|m| m.len() <= 4), "{seen:?}");
    for (i, relay) in slow.iter().enumerate().filter(|(i, _)| *i != FREED) {
        let own = months_of(&written(&db).await, *relay);
        assert!(own.is_empty(), "the slow relay of month {i} ended");
    }
    for &relay in &slow {
        role.release(relay);
    }
    role.stop().await;
    watcher.abort();
}
