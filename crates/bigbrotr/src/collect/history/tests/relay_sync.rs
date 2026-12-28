//! The windows that the operator asks with `relay sync` through the role (docs/spec/collect.md#relay-sync). The rows of
//! `job` and `sessions` are read with SQL of this file.

use super::asks::{steps_on, write_class};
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
    let corpus = synthetic_at(5, OCT_15).into_iter().chain(synthetic(5));
    bigbrotr_replay::Server::spawn(Config {
        corpus: corpus.collect(),
        relays: classes.len(),
        rate: Rate::off(),
        hostile: Vec::new(),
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
        until_ms: crate::date::now_ms() + 3_600_000,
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
