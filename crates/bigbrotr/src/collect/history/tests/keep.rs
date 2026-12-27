//! History asks nothing below the bottom that `keep` sets (docs/spec/collect.md#history-asks).

use bigbrotr_jobs::io::keep::{Keep, Limit};

use super::asks::{steps_on, walk_reqs, write_class};
use super::*;

/// 2023-07-01 and 2023-09-01, 00:00.
const JUL_1: u64 = 1_688_169_600;
const SEP_1: u64 = 1_693_526_400;

// Property: with `keep = "3 months"` at a clock of 2023-12-05 history asks a relay each second from 2023-09-01 on and
// none before, though `since` is 2023-07-01 and the relay holds an event of each month. After a round of `keep` with a
// size removed 2023-10, a relay that is added later is asked from 2023-11-01 on, and the first one nothing more.
// Restart: the second role starts after the removal, as collect does after the pause of a prune. Hostile: the months
// below hold events that the relay serves. Source of truth: the months by the calendar; `sessions FINAL` and the
// request log of the replay relays; the row of `prune_log` as `jobs::io::keep` writes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_bounds_history() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month(),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Paged; 2],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = relays(&db, &net).await;
    for (relay, _) in &relays {
        write_class(&db, *relay, Class::Paged).await;
    }
    let done = async |relay: RelayId, from: u64| {
        let written = written(&db).await;
        written
            .get(&relay.0)
            .is_some_and(|w| holds(w, from, START_S))
    };
    let with = |written: &str, limit, first_step| Wiring {
        keep: Keep {
            written: written.to_owned(),
            limit,
        },
        first_step,
        ..Wiring::default()
    };
    let (first, later) = (relays[0].0, relays[1].0);

    let wiring = with("3 months", Limit::Months(3), 0);
    let mut role = Role::start_with(&db, &relays[..1], JUL_1, wiring).await;
    role.until("the kept months", || done(first, SEP_1)).await;
    steps_on(&mut role, 3).await;
    let steps = role.steps();
    role.stop().await;
    let below = |i: usize, from: u64| {
        let asked = walk_reqs(&net, i).into_iter();
        // The probe asks with no `since`.
        asked
            .filter(|(since, _)| *since > 0 && *since < from)
            .count()
    };
    assert_eq!(below(0, SEP_1), 0, "{:?}", walk_reqs(&net, 0));

    db.clickhouse()
        .query(
            "INSERT INTO prune_log (id, at, what, arg, tables, state, step, rows, updated) \
             VALUES (1, now64(3), 'keep', '[202310]', ['events'], 'done', 3, 1, now64(3))",
        )
        .execute()
        .await
        .unwrap();
    let before = walk_reqs(&net, 0).len();
    let wiring = with("1TB", Limit::Size(1_000_000_000_000), steps);
    let mut role = Role::start_with(&db, &relays, JUL_1, wiring).await;
    role.until("the months after the removal", || done(later, NOV_1))
        .await;
    steps_on(&mut role, 3).await;
    role.stop().await;
    assert_eq!(below(1, NOV_1), 0, "{:?}", walk_reqs(&net, 1));
    assert_eq!(walk_reqs(&net, 0).len(), before);
}
