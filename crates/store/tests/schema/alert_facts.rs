//! What the alert rules of maintain read beside the status rows, through `Coordination`: when the last state was saved,
//! and the growth of the last 7 days (docs/spec/flow.md#alerts, docs/spec/flow.md#growth).

use std::pin::pin;
use std::time::Duration;

use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::installation::{self, Backup, Copies, Held, LastSaved};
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

// Property: before the first backup ended, the time counts from when a maintain first saw a target, also of a maintain that
// started again; a time that a clock ahead wrote becomes that of the call. From the first backup on it is its end, and a state
// that was saved is none; a person who lets go of the target begins anew. What the copies held is read as it was written.
// Source of truth: the values written here.
#[tokio::test]
async fn when_it_was_saved_last() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let at = |s: u64| t(DAY_START + s);
    for (now, want) in [(100, 100), (200, 100), (50, 50), (300, 50)] {
        let maintain = coordination(&db).await;
        let last = maintain.last_saved(at(now)).await.unwrap();
        assert_eq!(last, LastSaved::Target(at(want)), "{now}");
    }
    let maintain = coordination(&db).await;
    installation::saved(pg, at(400)).await.unwrap();
    assert_eq!(installation::saved_at(pg).await.unwrap(), Some(at(400)));
    let last = maintain.last_saved(at(500)).await.unwrap();
    assert_eq!(last, LastSaved::Target(at(50)));
    assert_eq!(maintain.copies().await.unwrap(), Copies::default());
    let held = Held {
        events: 167_314,
        held: 0,
        to: at(0),
    };
    let backup = Backup { at: at(450), held };
    installation::ended(pg, backup).await.unwrap();
    let last = maintain.last_saved(at(500)).await.unwrap();
    assert_eq!(last, LastSaved::Backup(at(450)));
    assert_eq!(maintain.copies().await.unwrap().last, Some(backup));
    installation::new_target(pg).await.unwrap();
    assert_eq!(maintain.copies().await.unwrap(), Copies::default());
    let last = maintain.last_saved(at(600)).await.unwrap();
    assert_eq!(last, LastSaved::Target(at(600)));
}

// Property (race): two maintain processes write the row of an hour at once: the second call waits for the row of the first,
// then writes none and is no error; after a rollback of the first the second writes its own. Source of truth: the open
// transaction of the test, and the rows by SQL.
#[tokio::test]
async fn two_maintain_at_once() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let second = coordination(&db).await;
    for (end, wrote) in [("ROLLBACK", true), ("COMMIT", false)] {
        pg.batch_execute("DELETE FROM status_hour").await.unwrap();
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
    // A removal of 500 on day 4: that day is left out, 60 in 6 days.
    let removed = daily(&[1_000, 1_010, 1_020, 1_030, 530, 540, 550, 560]);
    assert_eq!(growth(&removed, last(&removed)), Some(10));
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
