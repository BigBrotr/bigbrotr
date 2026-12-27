//! What the alert rules of maintain read beside the status rows, through `Coordination`: the backup facts and the
//! growth of the last 7 days (docs/spec/flow.md#alerts, docs/spec/flow.md#growth). The rows are written and read here
//! with SQL; the facts of real backups and verifies are in the ops tests (`verify::backup_facts_of_real_runs`).

use std::pin::pin;
use std::time::{Duration, SystemTime};

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::job::{BackupFacts, Cycle};
use bigbrotr_store::pg::rows::status_hour::{Hour, Reading, growth};
use bigbrotr_store::testkit::TempDb;

use crate::pg::{dump, sqlstate, until_blocked};
use crate::rows::{DAY_START, t};

const DAY: u64 = 86_400;
const HOUR: u64 = 3_600;
const GB: u64 = 1_000_000_000;

/// A `Coordination` of its own, as each maintain process has one.
async fn coordination(db: &TempDb) -> Coordination {
    Coordination::connect(&db.postgres_url()).await.unwrap()
}

/// A `Coordination` whose sessions are read-only, as on a standby.
async fn read_only(db: &TempDb) -> Coordination {
    let url = db.postgres_url();
    let url = if url.starts_with("postgres") {
        format!("{url}&options=-c%20default_transaction_read_only%3Don")
    } else {
        format!("{url} options='-c default_transaction_read_only=on'")
    };
    Coordination::connect(&url).await.unwrap()
}

// Property: `backup_facts` gives the end of the newest backup run that is done, whatever rows are beside it: a later
// verify, a later failed run, a run that goes on, a done row of no command, and args that are no object give no
// backup. A run that ended after the time of the read, by a clock that was ahead, is none. With no run it gives the
// start of the queued row, and it counts each chain that a proof marked bad. Source of truth: the rows planted here,
// and docs/spec/data.md#postgresql, "Backup runs".
#[tokio::test]
async fn backup_facts_read_the_runs() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let c = coordination(&db).await;
    let at = async |s: u64| c.backup_facts(t(s)).await.unwrap();
    assert_eq!(at(DAY_START).await, BackupFacts::default());

    pg.batch_execute(
        "INSERT INTO job (name, args, state, started, ended) VALUES \
           ('backup', '{\"by\": \"backup verify\"}', 'done', '2026-12-10 05:00Z', '2026-12-10 06:00Z'), \
           ('backup', '{\"by\": \"backup run\"}', 'failed', '2026-12-10 07:00Z', '2026-12-10 08:00Z'), \
           ('backup', '{\"by\": \"backup run\"}', 'running', '2026-12-10 09:00Z', NULL), \
           ('backup', NULL, 'done', '2026-12-10 09:00Z', '2026-12-10 10:00Z'), \
           ('backup', '[\"by\", \"backup run\"]', 'done', '2026-12-10 09:00Z', '2026-12-10 10:00Z'), \
           ('scrub', '{\"by\": \"backup run\"}', 'done', '2026-12-10 09:00Z', '2026-12-10 10:00Z'), \
           ('backup', NULL, 'queued', to_timestamp(1796774400), NULL)",
    )
    .await
    .unwrap();
    let first_sight = BackupFacts {
        target_at: Some(t(DAY_START)),
        // The run with no end, from its start on.
        began_ms: Some(1_796_893_200_000),
        moved_ms: Some(1_796_893_200_000),
        ..BackupFacts::default()
    };
    let later = DAY_START + 400 * 86_400;
    assert_eq!(at(later).await, first_sight);

    pg.batch_execute(
        "INSERT INTO job (name, args, state, started, ended) VALUES \
           ('backup', '{\"by\": \"backup run\"}', 'done', now(), to_timestamp(1796774400 + 7200)), \
           ('backup', '{\"by\": \"backup run\"}', 'done', now(), to_timestamp(1796774400 + 3600)); \
         INSERT INTO job (name, args, state, started, ended, checkpoint) VALUES \
           ('backup', '{\"by\": \"backup verify\"}', 'done', now(), now(), '{\"cycle\": {\"oldest_ms\": 1}}'), \
           ('backup', '{\"by\": \"backup verify\"}', 'done', now(), now(), '{\"cycle\": {\"cycle\": 3, \"done\": 41, \"total\": 112, \"unproven\": 1, \"oldest_ms\": 1796774400000, \"late\": 1}}'), \
           ('backup', '{\"by\": \"backup run\"}', 'failed', now(), now(), '{\"cycle\": null}'); \
         INSERT INTO backup_proof (tbl, partition, backup, piece, cycle, proven_at, result, chain_bad, record_bad) VALUES \
           ('events', '202611', 'b', 'p', 1, now(), 'fail', true, false), \
           ('pg:batch', '', 'b', 'p', 1, now(), 'fail', true, false), \
           ('events', '202612', 'b', 'p', 1, now(), 'fail', false, true), \
           ('sightings', '202612', 'b', 'p', 1, now(), 'ok', false, false); \
         UPDATE job SET checkpoint = '{\"moved_ms\": 1796893260000}' WHERE state = 'running'",
    )
    .await
    .unwrap();
    for (now, done) in [
        (later, Some(7_200)),
        (DAY_START + 7_200, Some(7_200)),
        (DAY_START + 7_199, Some(3_600)),
        (DAY_START + 3_599, None),
    ] {
        let want = BackupFacts {
            done_at: done.map(|s| t(DAY_START + s)),
            target_at: Some(t(DAY_START)),
            began_ms: Some(1_796_893_200_000),
            moved_ms: Some(1_796_893_260_000),
            bad_chains: 2,
            record_bad: 1,
            cycle: Some(Cycle {
                cycle: 3,
                done: 41,
                total: 112,
                unproven: 1,
                oldest_ms: 1_796_774_400_000,
                late: 1,
            }),
        };
        assert_eq!(at(now).await, want, "{now}");
    }
}

/// The `job` rows as (state, started), in id order.
async fn jobs(db: &TempDb) -> Vec<(String, Option<SystemTime>)> {
    db.postgres()
        .query("SELECT state, started FROM job ORDER BY id", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

// Property: the first call with a target writes one `queued` row with its time, and each later one, also of a maintain
// that started again, writes nothing. A failed run and a done verify are no backup, so the row is written beside them;
// after a done run none is. A queued row later than the call, by a clock that was ahead, gets the time of the call, and
// a done run later than the call is none. Restricted: a session that cannot write gets the error of the engine (25006)
// and changes no row, and its read still answers. Source of truth: the rows by SQL.
#[tokio::test]
async fn target_seen_once() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.batch_execute(
        "INSERT INTO job (name, args, state, started, ended) VALUES \
           ('backup', '{\"by\": \"backup run\"}', 'failed', to_timestamp(1), now()), \
           ('backup', '{\"by\": \"backup verify\"}', 'done', to_timestamp(2), now())",
    )
    .await
    .unwrap();
    let before = jobs(&db).await;
    let refused = read_only(&db).await;
    let e = refused.backup_target_seen(t(DAY_START)).await;
    assert_eq!(sqlstate(&e).as_deref(), Some("25006"), "{e:?}");
    assert_eq!(jobs(&db).await, before);
    assert_eq!(
        refused.backup_facts(t(DAY_START)).await.unwrap(),
        BackupFacts::default()
    );

    let first = coordination(&db).await;
    assert!(first.backup_target_seen(t(DAY_START)).await.unwrap());
    assert!(!first.backup_target_seen(t(DAY_START + 10)).await.unwrap());
    let restarted = coordination(&db).await;
    assert!(
        !restarted
            .backup_target_seen(t(DAY_START + 9_000))
            .await
            .unwrap()
    );
    let mut after = before;
    after.push(("queued".to_owned(), Some(t(DAY_START))));
    assert_eq!(jobs(&db).await, after);
    assert_eq!(
        restarted
            .backup_facts(t(DAY_START))
            .await
            .unwrap()
            .target_at,
        Some(t(DAY_START))
    );

    assert!(first.backup_target_seen(t(DAY_START - 60)).await.unwrap());
    after[2].1 = Some(t(DAY_START - 60));
    assert_eq!(jobs(&db).await, after);

    pg.batch_execute(
        "UPDATE job SET args = '{\"by\": \"backup run\"}', state = 'done', ended = to_timestamp(1796774400 + 20) \
         WHERE state = 'queued'",
    )
    .await
    .unwrap();
    after[2].0 = "done".to_owned();
    assert!(!first.backup_target_seen(t(DAY_START + 20)).await.unwrap());
    assert_eq!(jobs(&db).await, after);
    assert!(first.backup_target_seen(t(DAY_START + 19)).await.unwrap());
    after.push(("queued".to_owned(), Some(t(DAY_START + 19))));
    assert_eq!(jobs(&db).await, after);
}

// Property (race): two maintain processes see the target at once: the second call waits for the row of the first, then
// writes none and is no error, so one row is left, with the time of the first; after a rollback of the first the second
// writes its own. The same for the row of an hour. Source of truth: the open transaction of the test, and the
// rows by SQL.
#[tokio::test]
async fn two_maintain_at_once() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let second = coordination(&db).await;
    for (end, wrote) in [("ROLLBACK", true), ("COMMIT", false)] {
        pg.batch_execute("DELETE FROM job; DELETE FROM status_hour")
            .await
            .unwrap();
        pg.batch_execute("BEGIN").await.unwrap();
        pg.execute(
            "INSERT INTO job (name, state, started) VALUES ('backup', 'queued', $1)",
            &[&t(DAY_START)],
        )
        .await
        .unwrap();
        let mut call = pin!(second.backup_target_seen(t(DAY_START + 5)));
        until_blocked(pg, &mut call).await;
        pg.batch_execute(end).await.unwrap();
        assert_eq!(call.await.unwrap(), wrote, "{end}");
        let at = if wrote { DAY_START + 5 } else { DAY_START };
        assert_eq!(jobs(&db).await, [("queued".to_owned(), Some(t(at)))]);

        pg.batch_execute("BEGIN").await.unwrap();
        pg.execute(
            "INSERT INTO status_hour (hour, at, tables) VALUES ($1, $2, 7)",
            &[&hour(0), &t(DAY_START)],
        )
        .await
        .unwrap();
        let newer = sized(DAY_START + 5, 8);
        let mut call = pin!(second.put_hour(&newer));
        until_blocked(pg, &mut call).await;
        pg.batch_execute(end).await.unwrap();
        assert_eq!(call.await.unwrap(), wrote, "{end}");
        assert_eq!(hours(&db).await, [(hour(0), if wrote { 8 } else { 7 })]);
    }
}

/// The hour number of `DAY_START` plus `n` hours.
fn hour(n: i32) -> i32 {
    i32::try_from(DAY_START / HOUR).unwrap() + n
}

/// A row that holds the size of the tables alone.
fn sized(at: u64, tables: u64) -> Hour {
    Hour {
        at: t(at),
        tables,
        disk_free: None,
        memory: None,
        events: None,
        delay_ms: None,
    }
}

/// The `status_hour` rows as (hour, tables), in the order of the hours.
async fn hours(db: &TempDb) -> Vec<(i32, i64)> {
    db.postgres()
        .query("SELECT hour, tables FROM status_hour ORDER BY hour", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

// Property: the first tick of a UTC hour writes its row and each later one of the hour writes nothing, at both ends of
// the hour; the rows of 400 days before the newest stay and older ones go; a value that was not measured stays null,
// and one above the range of the column is its highest value; a read-only session writes none and still reads them all.
// Source of truth: the rows by SQL, and the numbers of the hours by hand.
#[tokio::test]
async fn one_row_per_hour() {
    let db = TempDb::new().await;
    let c = coordination(&db).await;
    assert_eq!(c.hours(0).await.unwrap(), []);
    let whole = Hour {
        at: t(DAY_START),
        tables: 10 * GB,
        disk_free: Some(u64::MAX),
        memory: Some(1),
        events: Some(0),
        delay_ms: Some(2_500),
    };
    assert!(c.put_hour(&whole).await.unwrap());
    let end = sized(DAY_START + HOUR - 1, 11 * GB);
    assert!(!c.put_hour(&end).await.unwrap());
    let next = sized(DAY_START + HOUR, 12 * GB);
    assert!(c.put_hour(&next).await.unwrap());
    let kept = Hour {
        disk_free: Some(i64::MAX.unsigned_abs()),
        ..whole
    };
    assert_eq!(c.hours(hour(0)).await.unwrap(), [kept, next]);
    assert_eq!(c.hours(hour(1)).await.unwrap(), [next]);

    let refused = read_only(&db).await;
    let e = refused.put_hour(&sized(DAY_START + 2 * HOUR, 1)).await;
    assert_eq!(sqlstate(&e).as_deref(), Some("25006"), "{e:?}");
    assert_eq!(refused.hours(0).await.unwrap(), [kept, next]);

    // 400 days after the first row it stays; an hour later it goes, and the second stays
    for (n, left) in [(9_600, 3), (9_601, 3)] {
        let at = DAY_START + u64::try_from(n).unwrap() * HOUR;
        assert!(c.put_hour(&sized(at, GB)).await.unwrap());
        assert_eq!(hours(&db).await.len(), left, "{n}");
    }
    assert_eq!(hours(&db).await[0].0, hour(1));
    assert_eq!(dump(db.postgres(), "status_hour").await.len(), 3);
}

// Property: the growth is known from the first day that is 7 days after another one, and it reads the first row of each
// day, not what a merge does to the size within one; a read-only session reads it too. Source of truth: 3 GB a day added
// here.
#[tokio::test]
async fn the_growth_is_from_day_to_day() {
    let db = TempDb::new().await;
    let c = coordination(&db).await;
    assert_eq!(c.growth_per_day(t(DAY_START)).await.unwrap(), None);
    // the install at 14:00, then two rows a day, of which the second is a merge in work
    c.put_hour(&sized(DAY_START + 14 * HOUR, 10 * GB))
        .await
        .unwrap();
    for n in 1..=20 {
        let (start, size) = (DAY_START + n * DAY, (10 + 3 * n) * GB);
        c.put_hour(&sized(start, size)).await.unwrap();
        c.put_hour(&sized(start + 9 * HOUR, size + 40 * GB))
            .await
            .unwrap();
        let known = (n >= 8).then_some(3 * GB);
        let now = t(start + DAY - 1);
        assert_eq!(c.growth_per_day(now).await.unwrap(), known, "day {n}");
    }
    let later = t(DAY_START + 21 * DAY);
    let refused = read_only(&db).await;
    assert_eq!(refused.growth_per_day(later).await.unwrap(), Some(3 * GB));
    // a maintain that was stopped for 20 days has one reading of the last 14
    c.put_hour(&sized(DAY_START + 40 * DAY, u64::MAX))
        .await
        .unwrap();
    let now = t(DAY_START + 40 * DAY);
    assert_eq!(c.growth_per_day(now).await.unwrap(), None);
}

// Property: a row that maintain wrote while the clock of the host was 40 days ahead hides no growth: the days before now
// stay, and the growth of now is known. Source of truth: 3 GB a day added here.
#[tokio::test]
async fn a_row_of_a_clock_ahead_hides_no_growth() {
    let db = TempDb::new().await;
    let c = coordination(&db).await;
    for n in 0..=9 {
        let row = sized(DAY_START + n * DAY, (10 + 3 * n) * GB);
        assert!(c.put_hour(&row).await.unwrap());
    }
    let ahead = sized(DAY_START + 49 * DAY, 38 * GB);
    assert!(c.put_hour(&ahead).await.unwrap());
    let now = t(DAY_START + 9 * DAY + HOUR);
    assert_eq!(c.growth_per_day(now).await.unwrap(), Some(3 * GB));
}

/// Readings at (seconds after `DAY_START`, bytes).
fn readings(rows: &[(u64, u64)]) -> Vec<Reading> {
    rows.iter()
        .map(|(s, bytes)| Reading {
            at: t(DAY_START + s),
            bytes: *bytes,
        })
        .collect()
}

// Property: the growth of docs/spec/flow.md#growth on each ordinary shape of the readings. Source of truth: the values
// worked by hand beside each case.
#[test]
fn growth_of_the_readings() {
    let daily = |bytes: &[u64]| {
        let rows: Vec<(u64, u64)> = bytes.iter().zip(0..).map(|(b, n)| (n * DAY, *b)).collect();
        readings(&rows)
    };
    let last = |r: &[Reading]| r.last().unwrap().at;
    // 7 days from 0 to 70: 10 a day.
    let week = daily(&[0, 10, 20, 30, 40, 50, 60, 70]);
    assert_eq!(growth(&week, last(&week)), Some(10));
    // One second less than 7 days, one reading, none.
    let mut short = week.clone();
    short[0].at = t(DAY_START + 1);
    assert_eq!(growth(&short, last(&short)), None);
    assert_eq!(growth(&week[7..], last(&week)), None);
    assert_eq!(growth(&[], last(&week)), None);
    // Only the last 7 days count: 1,000 on the day before them is not in the growth.
    let older = daily(&[0, 1_000, 1_010, 1_020, 1_030, 1_040, 1_050, 1_060, 1_070]);
    assert_eq!(growth(&older, last(&older)), Some(10));
    // A prune of 500 on day 4: that day is left out, 60 in 6 days.
    let pruned = daily(&[1_000, 1_010, 1_020, 1_030, 530, 540, 550, 560]);
    assert_eq!(growth(&pruned, last(&pruned)), Some(10));
    // Tables that only shrink, and tables of one size, do not grow.
    let shrinks = daily(&[80, 70, 60, 50, 40, 30, 20, 10]);
    assert_eq!(growth(&shrinks, last(&shrinks)), Some(0));
    let same = daily(&[5; 8]);
    assert_eq!(growth(&same, last(&same)), Some(0));
    // maintain stopped from day 1 to day 8: 80 in 8 days.
    let gap = readings(&[(0, 0), (8 * DAY, 80)]);
    assert_eq!(growth(&gap, last(&gap)), Some(10));
    // The last reading is 2 days old, then a second more: maintain does not tick.
    let at = last(&week);
    assert_eq!(growth(&week, at + Duration::from_secs(2 * DAY)), Some(10));
    assert_eq!(growth(&week, at + Duration::from_secs(2 * DAY + 1)), None);
    // The clock was set back below the last reading: that reading does not count, and 6 days are left.
    assert_eq!(growth(&week, at - Duration::from_secs(1)), None);
    // The largest sizes.
    let huge = daily(&[0, 0, 0, 0, 0, 0, 0, u64::MAX]);
    assert_eq!(growth(&huge, last(&huge)), Some(u64::MAX / 7));
}
