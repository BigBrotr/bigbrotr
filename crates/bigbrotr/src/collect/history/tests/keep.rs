//! History asks nothing below the bottom that `keep` sets (docs/spec/collect.md#history-asks).

use bigbrotr_jobs::io::keep::{self, Keep, Limit};
use bigbrotr_jobs::stats::run::Job;
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::ops::prune::statistics;

use super::asks::{covered_by, steps_on, walk_reqs, write_class};
use super::audit::{audits, on_the_plan};
use super::samples::fronted;
use super::*;

/// 2023-07-01, 2023-08-01 and 2023-09-01, 00:00.
const JUL_1: u64 = 1_688_169_600;
const AUG_1: u64 = 1_690_848_000;
const SEP_1: u64 = 1_693_526_400;

fn months(n: u32) -> Keep {
    Keep {
        written: format!("{n} months"),
        limit: Limit::Months(n),
    }
}

// Property: with `keep = "4 months"` at a clock of 2023-12-05 history asks a relay each second from 2023-08-01 on and
// none before, though `since` is 2023-07-01. After two rounds of `keep = "3 months"`, a day apart, removed 2023-08, a
// role with a size that the data never reaches asks a relay that is added now from 2023-09-01 on, and the first one no
// month again; the record holds no event of 2023-08. Hostile: both relays serve an event of each month below. Source
// of truth: the months by the calendar, the request log of the replay relays, `sessions FINAL` and `events` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_bounds_history() {
    let db = TempDb::new().await;
    let recent = [NOV_1, DEC_1].map(|start| synthetic_at(1, start + 86_400));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month()
            .into_iter()
            .chain(recent.into_iter().flatten())
            .collect(),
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
    let (first, later) = (relays[0].0, relays[1].0);
    let done = async |relay: RelayId, from: u64| {
        let written = written(&db).await;
        (written.get(&relay.0)).is_some_and(|w| holds(w, from, START_S))
    };
    // The probe asks with no `since`.
    let below = |i: usize, from: u64| {
        let mut asked = walk_reqs(&net, i);
        asked.retain(|(since, _)| *since > 0 && *since < from);
        asked
    };

    let wiring = Wiring {
        keep: months(4),
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays[..1], JUL_1, wiring).await;
    role.until("the kept months", || done(first, AUG_1)).await;
    steps_on(&mut role, 8).await;
    let first_step = role.steps();
    role.stop().await;
    assert_eq!(below(0, AUG_1), []);

    // A removal waits until every statistics table is built.
    for table in statistics::TABLES {
        let sql = format!(
            "INSERT INTO derived (tbl, done_ins, epoch, canon, rolled, state, updated) \
             VALUES ('{}', 20795, 1, 0, 0, 'ok', now())",
            table.table
        );
        db.postgres().batch_execute(&sql).await.unwrap();
    }
    let url = db.postgres_url();
    let job = Job {
        store: db.store(),
        postgres_url: &url,
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    };
    let mut removed = Vec::new();
    for now in [START_S, START_S + 86_400] {
        let now = UNIX_EPOCH + Duration::from_secs(now);
        let keep::Round::Done(done) = keep::round(job, &months(3), now).await.unwrap() else {
            panic!("a removal waits")
        };
        removed.extend(done.removed.map(|(month, _)| month.to_string()));
    }
    assert_eq!(removed, ["2023-08"]);

    let before = below(0, DEC_1);
    let wiring = Wiring {
        keep: Keep {
            written: "1000TB".to_owned(),
            limit: Limit::Size(1_000_000_000_000_000),
        },
        first_step,
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, JUL_1, wiring).await;
    role.until("the months after the removal", || done(later, SEP_1))
        .await;
    // A bottom that moves while collect runs has a row of its own, once, for each reader of the coverage; the row of the
    // first one is that of the start, which this harness has not.
    db.clickhouse()
        .query(
            "INSERT INTO prune_log VALUES (9, now64(3), 'keep', '[202309]', ['events'], 'done', 1, 1, now64(3))",
        )
        .execute()
        .await
        .unwrap();
    let logged = async || -> Vec<u64> {
        let ch = db.clickhouse();
        let rows = ch.query("SELECT since FROM config_log ORDER BY at");
        rows.fetch_all().await.unwrap()
    };
    role.until("the row of the new bottom", || async {
        !logged().await.is_empty()
    })
    .await;
    steps_on(&mut role, 8).await;
    role.stop().await;
    assert_eq!(logged().await, [OCT_1]);
    assert_eq!(below(1, SEP_1), []);
    assert_eq!(below(0, DEC_1), before);
    let august: u64 = db
        .clickhouse()
        .query("SELECT count() FROM events WHERE created_at >= ? AND created_at < ?")
        .bind(AUG_1)
        .bind(SEP_1)
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(august, 0);
}

// Property: a role that cannot read the bottom asks no relay anything of its history, and goes on once it can: a round
// removed 2023-08, and no session asks a second below 2023-09-01, though `since` is 2023-07-01. Failing input: the
// first read fails, and the bottom is then 0. Restricted: PostgreSQL does not give the table `job`. Source of
// truth: the request log of the replay relay, `sessions FINAL` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_plan_before_the_bottom_is_read() {
    let db = TempDb::new().await;
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month(),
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
    write_class(&db, relay, Class::Paged).await;
    db.clickhouse()
        .query(
            "INSERT INTO prune_log VALUES (1, now64(3), 'keep', '[202308]', ['events'], 'done', 1, 1, now64(3))",
        )
        .execute()
        .await
        .unwrap();
    let rename = async |from: &str, to: &str| {
        let sql = format!("ALTER TABLE {from} RENAME TO {to}");
        db.postgres().batch_execute(&sql).await.unwrap();
    };
    rename("job", "job_away").await;
    let wiring = Wiring {
        keep: Keep {
            written: "1000TB".to_owned(),
            limit: Limit::Size(1_000_000_000_000_000),
        },
        ..Wiring::default()
    };
    let mut role = Role::start_with(&db, &relays, JUL_1, wiring).await;
    steps_on(&mut role, 8).await;
    // The probe asks with no `since`.
    let walked = || {
        let mut asked = walk_reqs(&net, 0);
        asked.retain(|(since, _)| *since > 0);
        asked
    };
    assert_eq!(walked(), []);
    rename("job_away", "job").await;
    role.until("the months after the removal", || async {
        (written(&db).await.get(&relay.0)).is_some_and(|w| holds(w, SEP_1, START_S))
    })
    .await;
    steps_on(&mut role, 8).await;
    role.stop().await;
    let asked = walked();
    assert!(asked.iter().all(|(since, _)| *since >= SEP_1), "{asked:?}");
}

// Property: audits and the bottom of `keep` hold together: once no revisit is due, each month from the first one that
// `keep` keeps on is audited, and no audit asks a second below it, though the record covers an older month and `since` is
// older. Walks covered every month, so all are due at once, the newest first. Source of truth:
// docs/spec/collect.md#audit-schedule, #history-asks; `sessions FINAL`; the months by hand, `keep = "4 months"` on
// 2023-12-05.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audits_stay_above_the_bottom() {
    let db = TempDb::new().await;
    // A duration counts back from the newest month that the record reached: the relay holds events up to the last one.
    let recent = [NOV_1, DEC_1].map(|start| synthetic_at(1, start + 86_400));
    let net = bigbrotr_replay::Server::spawn(Config {
        corpus: one_a_month()
            .into_iter()
            .chain(recent.into_iter().flatten())
            .collect(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: vec![ReplayClass::Nip77(Nip77::default())],
        served_log: None,
    })
    .await
    .unwrap();
    let relays = vec![fronted(&db, net.addr(0).port(), Class::Nip77).await];
    let r = relays[0].0;
    let by_pages = (START_S, SessionMethod::Req);
    covered_by(&db, 1, r, &[(JUL_1, START_S)], by_pages).await;
    let wiring = Wiring {
        keep: months(4),
        ..on_the_plan()
    };
    let mut role = Role::start_with(&db, &relays, JUL_1, wiring).await;
    role.until("an audit of the first kept month", || async {
        (audits(&db, r).await.iter()).any(|a| a.covered.0 == AUG_1)
    })
    .await;
    steps_on(&mut role, 8).await;
    role.stop().await;
    let of: BTreeSet<u64> = (audits(&db, r).await.iter()).map(|a| a.covered.0).collect();
    let months = [AUG_1, SEP_1, OCT_1, NOV_1, DEC_1];
    assert_eq!(of, BTreeSet::from(months));
}
