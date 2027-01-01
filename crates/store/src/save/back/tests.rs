#![allow(clippy::unwrap_used)]

use super::*;
use crate::testkit::TempDb;

/// A row of `counted`.
#[derive(Clone, Debug, PartialEq, clickhouse::Row, serde::Deserialize)]
struct Counted {
    number: u32,
    day: u16,
    /// The last one that it knows.
    removal: u64,
    /// Each with its day.
    numbers: Vec<(u32, u16)>,
    /// Its day goes on.
    is_open: bool,
}

async fn now(db: &TempDb) -> Option<Counted> {
    let sql = "SELECT number, day, removal, CAST(numbers AS Array(Tuple(UInt32, UInt16))) AS numbers, until < toDateTime((toUInt64(day) + 1) * 86400) AS is_open FROM counted \
               ORDER BY number DESC LIMIT 1";
    let row = db.clickhouse().query(sql).fetch_optional();
    row.await.unwrap()
}

// Property: a restore puts the counts at the end of its last day: no number of a later day counts, a day whose number was
// joined with later ones is counted again, and a day of which nothing is left is never said to be counted. Source of truth:
// each case, by hand.
#[tokio::test]
async fn the_counts_are_of_the_last_day() {
    let night = |number, day, removal, numbers: &[(u32, u16)]| -> Counted {
        Counted {
            number,
            day,
            removal,
            numbers: numbers.to_vec(),
            is_open: false,
        }
    };
    let open = Counted {
        is_open: true,
        ..night(7, 30, 0, &[(7, 30)])
    };
    let three = [
        night(1, 30, 0, &[(1, 30)]),
        night(2, 31, 5, &[(1, 30), (2, 31)]),
        night(3, 32, 9, &[(1, 30), (2, 31), (3, 32)]),
    ];
    let joined = night(4, 32, 9, &[(4, 31), (3, 32)]);
    let with = |more: &Counted| [&three[..], std::slice::from_ref(more)].concat();
    let cases: [(&str, Vec<Counted>, u16, Option<Counted>); 7] = [
        ("nothing was counted", vec![], 31, None),
        ("the last night", three.to_vec(), 32, Some(three[2].clone())),
        (
            "the night before",
            three.to_vec(),
            31,
            Some(night(4, 31, 5, &[(1, 30), (2, 31)])),
        ),
        (
            "two nights that are one since",
            with(&joined),
            31,
            Some(night(5, 31, 5, &[(4, 31)])),
        ),
        ("the first of these two", with(&joined), 30, None),
        (
            "the open day, saved as it stood",
            vec![open.clone()],
            30,
            Some(open.clone()),
        ),
        ("the open day, which was not saved", vec![open], 29, None),
    ];
    let db = TempDb::new().await;
    for (case, rows, last, expected) in cases {
        run(db.store(), "TRUNCATE TABLE counted").await.unwrap();
        for c in rows {
            let until = u32::from(c.day) * 86_400 + if c.is_open { 3_600 } else { 86_400 };
            let sql = "INSERT INTO counted (number, day, map, removal, month, wrong, numbers, until, ended) \
                       SELECT ?, ?, 1, ?, NULL, 0, ?, toDateTime(?), now64(3)";
            let row = db
                .clickhouse()
                .query(sql)
                .bind(c.number)
                .bind(c.day)
                .bind(c.removal);
            row.bind(c.numbers).bind(until).execute().await.unwrap();
        }
        let last = Date::from_days(i64::from(last));
        counted_up_to(db.store(), last).await.unwrap();
        assert_eq!(now(&db).await, expected, "{case}");
    }
}
