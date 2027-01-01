#![allow(clippy::unwrap_used)]

use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::keep::{Facts, Since, Stored};
use bigbrotr_core::policy::Selector;

use super::*;
use crate::testkit::TempDb;
use crate::upkeep::fit;
use crate::upkeep::floor::Said;

fn day(text: &str) -> Date {
    Date::parse_day(text).unwrap()
}

fn at(text: &str) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(start_of(day(text)))
}

fn since(since: Since) -> Keep {
    Keep {
        events: Events::Since(since),
        ..Keep::ALL
    }
}

fn months(n: u32) -> Keep {
    since(Since::Months(n))
}

fn size(bytes: u64) -> Keep {
    Keep {
        events: Events::Size(bytes),
        ..Keep::ALL
    }
}

async fn version(db: &TempDb) -> i64 {
    let row = db
        .postgres()
        .query_one("SELECT version FROM rules_version", &[]);
    row.await.unwrap().get(0)
}

async fn in_force(db: &TempDb) -> InForce {
    read(db.store()).await.unwrap().unwrap()
}

async fn tonight(db: &TempDb, now: SystemTime) -> Option<Falls> {
    let sizes = Sizes::read(db.store()).await.unwrap();
    night(db.store(), &sizes, now).await.unwrap()
}

/// The code of `file`, which has to wait.
async fn waits(db: &TempDb, file: &Keep, now: SystemTime) -> String {
    match take(db.store(), file, now).await.unwrap() {
        Taken::Waits(wish, takes, _) => {
            assert!(wish.keep == *file && !takes.is_nothing());
            wish.code
        }
        taken => panic!("{file:?} does not wait: {taken:?}"),
    }
}

/// `each` events of 1,000 bytes in so many months from `first` on, come in on the first day of their month.
async fn events(db: &TempDb, first: &str, months: u32, each: u32) {
    let mut month = Date::parse_month(first).unwrap();
    for _ in 0..months {
        let sql = format!(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
             SELECT 1, unhex(repeat('07', 32)), {} + number, randomFixedString(32), '', [], \
             randomPrintableASCII(1000), 1000, 'full', {} FROM numbers({each})",
            start_of(month),
            month.days()
        );
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
        month = month.next_month();
    }
}

// Property: a file that takes something away changes nothing before the yes to exactly this change of this rule, one that
// takes nothing is in force at once, and a file that is put back takes its wish with it. Source of truth: the story.
#[tokio::test]
async fn a_file_that_takes_something_waits_for_its_yes() {
    let db = TempDb::new().await;
    let (store, now) = (db.store(), at("2027-01-15"));
    assert_eq!(read(store).await.unwrap(), None);
    // Nothing is stored yet, so the first file takes nothing.
    assert_eq!(take(store, &months(18), now).await.unwrap(), Taken::Same);
    let first = in_force(&db).await;
    assert_eq!(first.floors.events, start_of(day("2025-07-01")));
    let wider = take(store, &Keep::ALL, now).await.unwrap();
    assert_eq!(wider, Taken::InForce);
    assert_eq!(in_force(&db).await.floors, Floors::default());

    let before = version(&db).await;
    let eighteen = waits(&db, &months(18), now).await;
    assert_eq!(waits(&db, &months(18), now).await, eighteen);
    let twelve = waits(&db, &months(12), now).await;
    for code in [eighteen.as_str(), ""] {
        assert!(!yes(store, code, now).await.unwrap(), "{code}");
    }
    let rule = in_force(&db).await;
    assert_eq!((rule.keep, rule.floors), (Keep::ALL, Floors::default()));
    assert_eq!(version(&db).await, before);
    assert!(yes(store, &twelve, now).await.unwrap());
    let rule = in_force(&db).await;
    assert_eq!((&rule.keep, rule.wish), (&months(12), None));
    assert_eq!(rule.floors.events, start_of(day("2026-01-01")));
    assert_eq!(version(&db).await, before + 1);
    assert!(!yes(store, &twelve, now).await.unwrap(), "a second time");

    let six = waits(&db, &months(6), now).await;
    assert_eq!(take(store, &months(12), now).await.unwrap(), Taken::Same);
    assert!(!yes(store, &six, now).await.unwrap());
    assert_eq!(in_force(&db).await.wish, None);
}

// Property: a record that read relays before it had a rule has kept all, so the first file that takes something waits.
// Source of truth: the story.
#[tokio::test]
async fn a_record_without_a_rule_kept_all() {
    let db = TempDb::new().await;
    let read = "INSERT INTO readings (insert_day) VALUES (20000)";
    db.clickhouse().query_raw(read).execute().await.unwrap();
    let now = at("2027-01-15");
    waits(&db, &months(18), now).await;
    assert_eq!(in_force(&db).await.keep, Keep::ALL);
    // 20,000 days after 1970: the record began on 4 October 2024.
    let new = Keep {
        events: Events::New,
        ..Keep::ALL
    };
    let code = waits(&db, &new, now).await;
    assert!(yes(db.store(), &code, now).await.unwrap());
    assert_eq!(in_force(&db).await.floors.events, 20_000 * 86_400);
}

// Property: the floors of a time rise with the month and no further than the record came, and a writer hears of it only
// when they do. Source of truth: the calendar, by hand.
#[tokio::test]
async fn a_night_raises_the_floors_of_a_time() {
    let db = TempDb::new().await;
    let store = db.store();
    let keep = Keep {
        text: Since::Months(3),
        ..months(6)
    };
    take(store, &keep, at("2027-01-31")).await.unwrap();
    events(&db, "2026-12", 3, 1).await;
    let mut before = version(&db).await;
    for (today, from, text_from, rises) in [
        ("2027-01-31", "2026-07-01", "2026-10-01", 0),
        ("2027-02-01", "2026-08-01", "2026-11-01", 1),
        ("2027-02-02", "2026-08-01", "2026-11-01", 0),
        // the clock is ahead, or the record stands still
        ("2031-07-01", "2026-08-01", "2026-11-01", 0),
    ] {
        for _ in 0..2 {
            let falls = tonight(&db, at(today)).await;
            assert_eq!(falls, Some(Falls::Nothing));
        }
        let floors = Floors {
            events: start_of(day(from)),
            text: start_of(day(text_from)),
        };
        assert_eq!(in_force(&db).await.floors, floors, "{today}");
        assert_eq!(version(&db).await, before + rises, "{today}");
        before += rises;
    }
}

// Property: a month goes for the size a day after it was said and not before, and never for a rule that a person changed
// meanwhile. Source of truth: the story.
#[tokio::test]
async fn a_month_goes_for_the_size_a_day_after_it_was_said() {
    let db = TempDb::new().await;
    let (store, pg) = (db.store(), db.postgres());
    events(&db, "2026-01", 5, 200).await;
    let small = size(100_000);
    keep_rule::first(pg, &small, Floors::default())
        .await
        .unwrap();
    let before = version(&db).await;
    let now = at("2026-05-20");
    let hour = |n: u64| now + Duration::from_secs(n * 3_600);
    // More than a day's share of the size, so one month alone.
    let said = Said {
        to: Partition::new(202_601).unwrap(),
        at_ms: unix_ms(now),
    };
    for n in [0, 23] {
        let falls = tonight(&db, hour(n)).await;
        assert_eq!(falls, Some(Falls::Later(said)), "{n}");
    }
    let rule = in_force(&db).await;
    assert_eq!((rule.floors, rule.said), (Floors::default(), Some(said)));
    let months = Sizes::read(store).await.unwrap().months;
    assert_eq!(next(&rule, &months), Some((said.to, day("2026-05-21"))));
    assert_eq!(version(&db).await, before);

    let seen = see(store, &small, DiskFreeMin::Bytes(300), now).await;
    let seen = seen.unwrap();
    assert_eq!((seen.taken, seen.goes), (Taken::Same, None));
    assert_eq!(seen.next, Some((said.to, day("2026-05-21"))));
    assert!(seen.at_size.is_some_and(|at| at.history_stops == 500));

    let falls = tonight(&db, hour(24)).await;
    assert_eq!(falls, Some(Falls::Now(said.to)));
    let rule = in_force(&db).await;
    assert_eq!(rule.floors.events, start_of(day("2026-02-01")));
    assert_eq!((rule.said, version(&db).await), (None, before + 1));

    // A night that read the old rule writes nothing over the new one.
    assert_eq!(take(store, &Keep::ALL, now).await.unwrap(), Taken::InForce);
    let all = in_force(&db).await;
    let late = keep_rule::night(pg, &small, rule.floors, Some(said)).await;
    assert!(!late.unwrap());
    assert_eq!(in_force(&db).await, all);
}

// Property: what a person sees before the yes is what the rule says of each event, one by one. Source of truth:
// `Rule::stored`, which has its own table of cases.
#[tokio::test]
async fn a_person_sees_what_goes() {
    let db = TempDb::new().await;
    let world = fit::tests::world();
    fit::tests::fill(&db, &world).await;
    let sizes = Sizes::read(db.store()).await.unwrap();
    for keep in fit::tests::rules() {
        let floors = Floors::default().on(&keep, day("2026-06-15"));
        let rule = wish::of((&keep, floors)).unwrap();
        let goes = goes(db.store(), &rule, &sizes).await.unwrap();
        let of = |stored| -> Vec<&Facts> {
            let all = world.iter();
            all.filter(|e| rule.stored(e) == stored).collect()
        };
        let in_months: u64 = goes.months.iter().map(|m| m.events).sum();
        let gone = crate::count(of(Stored::Nothing).len());
        assert_eq!(in_months + goes.events, gone, "{keep:?}");
        let texts = of(Stored::WithoutText);
        let lens: Vec<u64> = texts.iter().map(|e| e.content_len.into()).collect();
        assert_eq!(
            (goes.texts, goes.text_bytes),
            (crate::count(lens.len()), lens.iter().sum())
        );
        assert!(goes.months.iter().all(|m| m.bytes > 0));
        assert!(goes.months.is_sorted_by_key(|m| m.month.start()));
    }
}

// Property: of a time a person knows the day on which the oldest month goes, of all others none. Source of truth: the
// calendar, by hand.
#[test]
fn which_month_goes_next() {
    let held = [0, 202_411, 202_412, 1].map(|m| (Partition::new(m).unwrap(), 1));
    for (keep, from, held, goes) in [
        (months(18), "1970-01-01", &held[..], Some((0, "2021-07-01"))),
        (
            months(18),
            "2024-11-01",
            &held,
            Some((202_411, "2026-06-01")),
        ),
        (
            months(18),
            "2024-12-01",
            &held,
            Some((202_412, "2026-07-01")),
        ),
        // only the made-up dates are left
        (months(18), "2025-01-01", &held, None),
        (months(18), "1970-01-01", &[], None),
        (months(u32::MAX), "1970-01-01", &held, None),
        (
            since(Since::Day(day("2024-12-01"))),
            "2024-12-01",
            &held,
            None,
        ),
        (Keep::ALL, "1970-01-01", &held, None),
        (size(1), "1970-01-01", &held, None),
    ] {
        let rule = InForce {
            floors: Floors {
                events: start_of(day(from)),
                text: 0,
            },
            keep,
            wish: None,
            said: None,
        };
        let got = next(&rule, held).map(|(month, on)| (month.value(), on));
        assert_eq!(got, goes.map(|(m, on)| (m, day(on))), "{rule:?}");
    }
}

// Property: a person hears before the yes what a size cannot bring: the newest months stay above it, and history can stop
// for the disk before the record reaches it. Source of truth: the bytes by hand.
#[test]
fn what_a_size_comes_to() {
    let months = [202_601, 202_602, 202_603, 202_604, 202_605].map(|m| Partition::new(m).unwrap());
    let sizes = Sizes {
        used: 100,
        months: months.map(|m| (m, 15)).to_vec(),
        reached: months.iter().rev().take(3).copied().collect(),
    };
    for (size, above, free) in [(60, 10, 90), (70, 0, 80), (100, 0, 50), (400, 0, 0)] {
        let at = AtSize {
            above,
            free,
            history_stops: 20,
        };
        assert_eq!(sizes.at(size, 50, 20, day("2026-05-20")), at, "{size}");
    }
}

// Property: the code of a yes is for one change of one rule. Source of truth: the table.
#[test]
fn each_change_has_its_own_code() {
    let text = Keep {
        text_max: Some(1),
        ..Keep::ALL
    };
    let kind = Keep {
        kinds: vec![(Selector::Encrypted, Stored::Nothing)],
        ..Keep::ALL
    };
    let all = [Keep::ALL, months(18), months(19), size(18), text, kind];
    let mut codes = std::collections::BTreeSet::new();
    for (n, rule) in all.iter().enumerate() {
        for wish in &all {
            assert_eq!(code(rule, wish), code(rule, wish));
            codes.insert(code(rule, wish));
        }
        assert_eq!(codes.len(), (n + 1) * all.len());
    }
}
