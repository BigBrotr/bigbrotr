#![allow(clippy::unwrap_used)]

use std::time::Duration;

use bigbrotr_core::keep::{Events, Facts, Keep, Since, Stored};
use bigbrotr_core::policy::Selector;
use bigbrotr_core::time::Date;
use bigbrotr_core::{EventId, PubKey, clock};

use super::*;
use crate::testkit::TempDb;
use crate::upkeep::floor::Floors;
use crate::upkeep::wish;

const DAY: u64 = 86_400;
/// 2024-01-01 and 2026-06-15.
const FIRST: u64 = 1_704_067_200;
const TODAY: &str = "2026-06-15";

/// Every kind of each sort, on both sides of each edge of `rules` and far from them, with no text, one at the limit and one
/// above it. A month more is a second more.
pub(in crate::upkeep) fn world() -> Vec<Facts> {
    let mut all = Vec::new();
    let months = [0, 10, 11, 12, 29, 30]
        .map(|n| FIRST + n * 30 * DAY + 7)
        .into_iter();
    for created_at in months.chain([0, 1_767_225_599, 1_767_225_600, 2_208_988_800]) {
        for kind in [0, 1, 3, 4, 5, 7, 1059, 10_002, 30_023] {
            for content_len in [0, 10, 11] {
                let n = u32::try_from(all.len()).unwrap();
                let mut id = [0; 32];
                id[..4].copy_from_slice(&n.to_be_bytes());
                all.push(Facts {
                    id: EventId(id),
                    pubkey: PubKey([7; 32]),
                    kind: Kind(kind),
                    created_at,
                    content_len,
                });
            }
        }
    }
    all
}

/// Writes `world` into the record, each event with one copy and its rows in the indexes.
pub(in crate::upkeep) async fn fill(db: &TempDb, world: &[Facts]) {
    let rows = world.iter().map(|e| {
        let id = hex::encode(e.id.0);
        format!(
            "({}, {}, unhex('{id}'), {})",
            e.kind.0, e.created_at, e.content_len
        )
    });
    let rows = rows.collect::<Vec<_>>().join(", ");
    for sql in [
        "CREATE TABLE world (kind UInt16, created_at UInt64, id FixedString(32), len UInt32) ENGINE = Memory".to_owned(),
        format!("INSERT INTO world VALUES {rows}"),
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, insert_day) \
         SELECT kind, unhex(repeat('07', 32)), created_at, id, '', [], repeat('x', len), len, 20000 FROM world".to_owned(),
        "INSERT INTO copy_changes (created_at, id, relay_url_id, change_number, method, first, kind) \
         SELECT created_at, id, 1, 0, 'req', (20000, now64(3), unhex(repeat('07', 8))), kind FROM world".to_owned(),
        "INSERT INTO ids SELECT substring(id, 1, 8), created_at, kind, unhex('07070707') FROM world".to_owned(),
    ] {
        db.clickhouse().query_raw(&sql).execute().await.unwrap();
    }
}

pub(in crate::upkeep) fn rules() -> Vec<Keep> {
    let day = |text| Date::parse_day(text).unwrap();
    let all = Keep::ALL;
    vec![
        Keep {
            events: Events::Since(Since::Months(18)),
            text: Since::Day(day("2026-01-01")),
            text_max: Some(10),
            kinds: vec![
                (Selector::Kind(Kind(7)), Stored::Nothing),
                (Selector::Encrypted, Stored::WithoutText),
            ],
            ..all.clone()
        },
        // the profiles go only by a line of their own
        Keep {
            events: Events::Since(Since::Day(day("2026-06-01"))),
            kinds: vec![(Selector::Kind(Kind(0)), Stored::Nothing)],
            others: Stored::WithoutText,
            ..all.clone()
        },
        all,
    ]
}

/// A row of `not_read`.
#[derive(clickhouse::Row, serde::Deserialize)]
struct Lost {
    created_from: u64,
    created_to: u64,
    kinds: Vec<(u16, u16)>,
}

/// The events of `world` that the record holds, each with the length of its text, by id.
async fn held(db: &TempDb) -> Vec<(String, u64)> {
    let sql = "SELECT lower(hex(id)) AS event, toUInt64(length(content)) FROM events FINAL ORDER BY event";
    db.clickhouse().query(sql).fetch_all().await.unwrap()
}

// Property: what the record holds once the worker is done is what the rule says of each event, one by one: whole, without
// its text, or not at all, and with it its copies and its rows in the indexes; wherever it is killed, however large a month
// is, and a second time it finds nothing. And `not_read` names what went, and nothing else. Source of truth: `Rule::stored`, which has its own table
// of cases.
#[tokio::test]
async fn the_record_comes_to_the_rule() {
    let today = Date::parse_day(TODAY).unwrap();
    let min = DiskFreeMin::Bytes(1);
    let comes = async |keep: Keep| {
        let db = TempDb::new().await;
        // As on a month above 50 GB, which the engine drops only for a statement that says so.
        let refuses = "max_partition_size_to_drop = 1, max_table_size_to_drop = 1";
        let store = &db.store_limited(refuses).await;
        let world = world();
        fill(&db, &world).await;
        let rule = wish::of((&keep, Floors::default().on(&keep, today))).unwrap();
        let version = door::rule(store).await.unwrap().1;
        // Killed a moment later each time, until one run comes to the end.
        let mut lives_ms = 1;
        loop {
            let run = async {
                while step(store, (&rule, version), u16::MAX, min, clock::now())
                    .await
                    .unwrap()
                    == Turn::More
                {}
                while free(store, min).await.unwrap() == Turn::More {}
            };
            match tokio::time::timeout(Duration::from_millis(lives_ms), run).await {
                Ok(()) => break,
                Err(_) => lives_ms *= 2,
            }
        }
        assert_eq!(
            step(store, (&rule, version), u16::MAX, min, clock::now())
                .await
                .unwrap(),
            Turn::Done
        );

        let of_rule = world.iter().filter_map(|e| {
            let len = match rule.stored(e) {
                Stored::Nothing => return None,
                Stored::WithoutText => 0,
                Stored::Whole => u64::from(e.content_len),
            };
            Some((hex::encode(e.id.0), len))
        });
        let of_rule: Vec<(String, u64)> = of_rule.collect();
        let got = held(&db).await;
        assert!(
            !got.is_empty() && got == of_rule,
            "{keep:?}: {} of {}",
            got.len(),
            of_rule.len()
        );
        let lost = "SELECT DISTINCT created_from, created_to, kinds FROM not_read";
        let lost: Vec<Lost> = db.clickhouse().query(lost).fetch_all().await.unwrap();
        let names = |lost: &Lost, e: &Facts| {
            (lost.created_from..lost.created_to).contains(&e.created_at)
                && (lost.kinds.iter()).any(|(a, b)| (*a..=*b).contains(&e.kind.0))
        };
        for e in &world {
            let is_named = lost.iter().any(|lost| names(lost, e));
            assert_eq!(is_named, rule.stored(e) == Stored::Nothing, "{e:?}");
        }
        assert!(lost.iter().all(|lost| world.iter().any(|e| names(lost, e))));
        let copies = "SELECT lower(hex(id)) AS event FROM copy_changes ORDER BY event";
        let copies: Vec<String> = db.clickhouse().query(copies).fetch_all().await.unwrap();
        assert!(copies.iter().eq(got.iter().map(|(id, _)| id)));
        let ids = "SELECT count() FROM ids";
        let ids: u64 = db.clickhouse().query(ids).fetch_one().await.unwrap();
        assert_eq!(ids, crate::count(got.len()));
        let marked = "SELECT count() FROM system.parts WHERE database = currentDatabase() AND active \
                      AND has_lightweight_delete";
        let marked: u64 = db.clickhouse().query(marked).fetch_one().await.unwrap();
        assert_eq!(marked, 0, "deleted rows are still on the disk");
        let sizes = disk::partitions(store).await.unwrap();
        assert_eq!(old_months(&rule, &sizes), []);
    };
    futures_util::future::join_all(rules().into_iter().map(comes)).await;
}

// Property: what the counts do not hold yet stays with its copies and its rows in the indexes, and goes once they hold it.
// Source of truth: the insert day of every event of the world, 20,000.
#[tokio::test]
async fn what_is_not_counted_stays() {
    let today = Date::parse_day(TODAY).unwrap();
    let min = DiskFreeMin::Bytes(1);
    let keep = Keep {
        text: Since::All,
        text_max: None,
        ..rules().remove(0)
    };
    let db = TempDb::new().await;
    let (store, world) = (db.store(), world());
    fill(&db, &world).await;
    let rule = wish::of((&keep, Floors::default().on(&keep, today))).unwrap();
    for (lacks, does_wait) in [(20_000, true), (20_001, false)] {
        assert_eq!(waits(store, &rule, lacks).await.unwrap(), does_wait);
    }
    let version = door::rule(store).await.unwrap().1;
    let end = async {
        loop {
            match step(store, (&rule, version), 20_000, min, clock::now())
                .await
                .unwrap()
            {
                Turn::More => {}
                turn => break turn,
            }
        }
    };
    assert_eq!(end.await, Turn::Waits(Waits::Counts));
    for table in ["events", "copy_changes", "ids"] {
        let sql = format!("SELECT count() FROM {table}");
        let rows: u64 = db.clickhouse().query(&sql).fetch_one().await.unwrap();
        assert_eq!(rows, crate::count(world.len()), "{table}");
    }
    while step(store, (&rule, version), 20_001, min, clock::now())
        .await
        .unwrap()
        == Turn::More
    {}
    let stays = world.iter().filter(|e| rule.stored(e) != Stored::Nothing);
    assert_eq!(held(&db).await.len(), stays.count());
}

// Property: a row that is marked as deleted leaves the disk, in whatever table it stands, as in a statistics table that a
// removed pubkey left, and no other row does. Source of truth: the engine, told to show the marked rows too.
#[tokio::test]
async fn what_is_marked_leaves_the_disk() {
    let db = TempDb::new().await;
    for sql in [
        "INSERT INTO author_kind SELECT repeat(char(number), 32), 1, 1, 1, 1, 1 FROM numbers(3)",
        "DELETE FROM author_kind WHERE pubkey = repeat(char(1), 32)",
    ] {
        db.clickhouse().query(sql).execute().await.unwrap();
    }
    let on_disk = async || -> u64 {
        let sql = "SELECT count(pubkey) FROM author_kind SETTINGS apply_deleted_mask = 0";
        db.clickhouse().query(sql).fetch_one().await.unwrap()
    };
    assert_eq!(on_disk().await, 3);
    while free(db.store(), DiskFreeMin::Bytes(1)).await.unwrap() == Turn::More {}
    assert_eq!(on_disk().await, 2);
}
