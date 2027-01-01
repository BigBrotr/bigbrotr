#![allow(clippy::unwrap_used)]

use bigbrotr_core::Kind;
use proptest::prelude::*;

use super::{FROM_2040, OF_STANDING, any_of, month, name, partition, words};
use crate::testkit::TempDb;

// Property: each partition has its name and its words, and only a month is a month. Source of truth: the texts that a
// person reads, written here.
#[test]
fn a_partition_has_a_name() {
    const KINDS: &str = "kinds 0, 3, 5, 62 and 10002";
    for (p, of, in_words) in [
        (202_603, "2026-03", "March 2026"),
        (202_012, "2020-12", "December 2020"),
        (0, "before 2020", "before 2020"),
        (FROM_2040, "from 2040", "from 2040"),
        (OF_STANDING, KINDS, KINDS),
    ] {
        assert_eq!((name(p).as_str(), words(p).as_str()), (of, in_words));
        let of_month = (p > 2).then(|| of.to_owned());
        assert_eq!(month(p).map(|m| m.to_string()), of_month);
    }
    assert_eq!(
        any_of([202_611, 2, 202_611]),
        "_partition_id IN ('2', '202611')"
    );
}

// Property: `partition` gives the partition that the engine puts a row of `events` and of `copy_changes` in, for every
// kind, at the turn of each time that has no month and of a month in a leap year. Source of truth: the partition key of
// both tables, run by the engine that has them.
#[tokio::test]
async fn the_engine_works_out_the_same_partition() {
    let db = TempDb::new().await;
    let keys: Vec<(String, String)> = db
        .clickhouse()
        .query(
            "SELECT name, partition_key FROM system.tables WHERE database = currentDatabase() \
             AND name IN ('events', 'copy_changes') ORDER BY name",
        )
        .fetch_all()
        .await
        .unwrap();
    let [(_, copies), (_, events)] = &keys[..] else {
        panic!("{keys:?}")
    };
    assert_eq!(copies, events);
    let (kinds, times) = (
        "arrayMap(n -> toUInt16(n), range(65536))",
        "arrayResize([0], 65536)",
    );
    let every_kind =
        format!("SELECT arrayMap((kind, created_at) -> toUInt32({events}), {kinds}, {times})");
    let theirs: Vec<u32> = db
        .clickhouse()
        .query(&every_kind)
        .fetch_one()
        .await
        .unwrap();
    let ours: Vec<u32> = (0..=u16::MAX)
        .map(|kind| partition(Kind(kind), 0))
        .collect();
    assert!(ours == theirs, "a kind is in another partition");

    let mut rows: Vec<(u16, u64)> = Vec::new();
    for at in [
        0,
        1_577_836_799,
        1_577_836_800,
        1_582_934_400, // 2020-02-29
        1_583_020_799,
        1_583_020_800,
        2_208_988_799,
        2_208_988_800,
        u64::MAX,
    ] {
        rows.extend([(1, at), (3, at)]);
    }
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let any = (any::<u16>(), 1_500_000_000u64..2_300_000_000).boxed();
    rows.extend((0..2_000).map(|_| any.new_tree(&mut runner).unwrap().current()));
    let (kinds, times): (Vec<u16>, Vec<u64>) = rows.iter().copied().unzip();
    let theirs: Vec<u32> = db
        .clickhouse()
        .query(&format!(
            "SELECT arrayMap((kind, created_at) -> toUInt32({events}), ?, ?)"
        ))
        .bind(&kinds)
        .bind(&times)
        .fetch_one()
        .await
        .unwrap();
    let ours: Vec<u32> = (rows.iter().map(|&(kind, at)| partition(Kind(kind), at))).collect();
    assert_eq!(ours, theirs);
}
