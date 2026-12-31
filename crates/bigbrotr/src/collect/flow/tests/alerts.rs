//! The alert rules on the rows that the flow of collect writes (docs/spec/flow.md#alerts).

use bigbrotr_core::clock;
use bigbrotr_store::coordination::Ledger;
use bigbrotr_store::pg::rows::alert_state::State;

use super::stages::{lag_gone, received_by_sql};
use super::*;
use crate::alerts::{self, Beside, Previous};
use crate::render::form::float;
use crate::status;

/// The next tick, 10 s after `at`, then the evaluation of the rules on the `governor` row that it wrote: the value of
/// `LiveLagHigh` while it fires.
async fn tick(
    role: &mut Role,
    db: &TempDb,
    prev: &mut Previous,
    at: &mut SystemTime,
) -> Option<String> {
    *at += Duration::from_secs(10);
    role.tick(*at).await;
    evaluated(db, prev, *at).await
}

async fn evaluated(db: &TempDb, prev: &mut Previous, at: SystemTime) -> Option<String> {
    let rows = status::Rows {
        governor: rows::governor::read(db.postgres()).await.unwrap(),
        epochs: Vec::new(),
        ledger: Ledger::default(),
        roles: Vec::new(),
        sessions: rows::role_status::Sessions::new(),
        open_epoch: bigbrotr_store::writer::Lanes::default(),
        alerts: Vec::new(),
        growth_per_day: None,
        backup: rows::job::BackupStatus::default(),
        seen: None,
        stored: None,
        path: bigbrotr_core::path::Kept::default(),
    };
    let (derived, now) = (status::tests::derived(), unix_ms(at));
    let inputs = alerts::inputs(&rows, &[], &derived, &Beside::default(), now).unwrap();
    *prev = alerts::evaluate(&inputs, prev, now).next;
    let rows = prev.rows();
    let row = rows.iter().find(|r| r.alert == "LiveLagHigh").unwrap();
    (row.state == State::Firing).then(|| row.value.clone().unwrap())
}

// alerts::live_lag_high_while_an_epoch_is_held (#2313). Property: while an epoch is held for good and a live copy waits
// for it, `LiveLagHigh` fires once the lag has been above 5 s for 5 min, with the age of the copy and what holds it, the
// write that does not end, stays while the epoch is held, and ends once it is acknowledged; with a lag of 0 for longer
// than the 5 min it does not fire. Restricted:
// PostgreSQL refuses the `batch` row of each epoch, so none is acknowledged. Race: the held epoch is that of the copy or
// one sealed just before it, and the chain tries it again between the ticks. Source of truth: docs/spec/flow.md#alerts
// (the row `LiveLagHigh`, "for 5 min" of ticks each 10 s: the 31st tick with a lag above 5 s is the first that fires);
// the receive time by SQL (`sightings.first_seen`); the time of each tick by hand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_lag_high_while_an_epoch_is_held() {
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
    let relays = relays(&db, &net, 1).await;
    let mut role = Role::start(&db, Counter::from(0), calm(), Hot::Every).await;
    let (relay, url) = &relays[0];
    role.spawn(*relay, url);
    role.live(*relay, Status::Open).await;
    let (mut prev, mut at) = (Previous::default(), SystemTime::now());
    for n in 0..35 {
        let fires = tick(&mut role, &db, &mut prev, &mut at).await;
        assert_eq!(fires, None, "tick {n} with no copy");
    }

    db.refuse_insert_postgres("batch").await;
    let e = synthetic_at(1, wall_s()).remove(0);
    net.publish(0, e.clone());
    let tally = role.tally.clone();
    reached("the copy waits", || async {
        tally.live_lag_s(clock::now_ms() + 1_000) > 0.0
    })
    .await;
    let mut held = Vec::new();
    for _ in 1..=40 {
        let fires = tick(&mut role, &db, &mut prev, &mut at).await;
        held.push((unix_ms(at), fires));
    }

    db.allow_insert_postgres("batch").await;
    // Only now: the held epoch can be one before that of the copy, which then has no row yet.
    let received = received_by_sql(&db, *relay, &e).await;
    for (n, (at, fires)) in (1..).zip(held) {
        let age = float(u64::try_from(at - received).unwrap()) / 1000.0;
        let want = format!("live lag {age:.2} s: the writes of the database take too long");
        let want = (n > 30).then_some(want);
        assert_eq!(fires, want, "tick {n} with the epoch held");
    }
    let at = lag_gone(&mut role, at).await;
    assert_eq!(evaluated(&db, &mut prev, at).await, None);
    role.stop().await;
}
