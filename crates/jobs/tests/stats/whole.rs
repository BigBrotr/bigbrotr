//! The tables of lists that a day changes for its authors alone (docs/spec/statistics.md#changed-authors).

use bigbrotr_jobs::stats::rebuild::{self, Removed};

use crate::rebuild::{prune_before, rows, trigger};
use crate::rig::{A, ALIAS, B, D, DAY, Ev, ONE, Rig, T, after, hex32};

const LISTS: [&str; 2] = ["list_span", "write_relay_span"];

/// The numbers of splitmix64 from `seed`, so each run of a test writes the same versions.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

/// `n` versions of the lists of five authors that enter on the insert day `day`: with a few keys or relays, at times of
/// two months in no order, some at one second and some dated more than a day after they came, one of six at `meta`.
fn versions(numbers: &mut Numbers, day: i32, n: u64) -> Vec<Ev> {
    let arrived = u64::try_from(day).unwrap() * DAY;
    (0..n)
        .map(|i| {
            let author = hex32(u8::try_from(numbers.below(5) * 60).unwrap(), 1);
            let kind = [3, 10_000, 10_002][usize::try_from(numbers.below(3)).unwrap()];
            let at = match numbers.below(8) {
                0 => arrived + 3 * DAY,
                1 => T - 7 * DAY,
                2 => T - 50 * DAY,
                _ => arrived - numbers.below(40 * 24) * 3_600,
            };
            let id = hex32(
                u8::try_from(numbers.below(256)).unwrap(),
                u64::try_from(day).unwrap() * 1_000 + i,
            );
            let mut event = Ev::new(kind, &author, at, &id, day).arrives(arrived + i);
            for _ in 0..numbers.below(5) {
                event = if kind == 10_002 {
                    let url = [A, B, ALIAS][usize::try_from(numbers.below(3)).unwrap()];
                    let marker = ["", "read", "write"][usize::try_from(numbers.below(3)).unwrap()];
                    event.tag(&["r", url, marker])
                } else {
                    event.tag(&["p", &hex32(0xb0, numbers.below(4))])
                };
            }
            if numbers.below(6) == 0 {
                event = event.level("meta");
            }
            event
        })
        .collect()
}

/// Rebuilds the two tables, which hold the same rows before and after it.
async fn equals_a_rebuild(rig: &Rig, day: i32) {
    let of_days = [rows(rig, LISTS[0]).await, rows(rig, LISTS[1]).await];
    let ran = rebuild::run(rig.job(), &LISTS, Removed::Keep, after(day), ONE).await;
    let failed = ran.unwrap().unwrap().failed;
    assert!(failed.is_empty(), "{failed:?}");
    for (table, of_days) in LISTS.into_iter().zip(of_days) {
        assert_eq!(of_days, rows(rig, table).await, "{table} on the day {day}");
    }
}

// Property: a day reads the lists of the authors with a new version alone, and after each day the two tables equal a
// rebuild from every version: with versions in a random order, late ones between two older ones, two of one second, a
// date in the future, lists at `meta`, and an author whose every version is new. A prune of a month takes the versions of
// it out by the rebuild that it queues, and the day after it goes on right. Source of truth: the rebuild, whose rows
// `graph::follow_span_equals_direct` and `authors::relay_list_equals_direct` compare with the record.
#[tokio::test]
async fn changed_authors_equals_rebuild() {
    let rig = Rig::new().await;
    let mut numbers = Numbers(2_675);
    for day in D..D + 4 {
        rig.write(&versions(&mut numbers, day, 14)).await;
        rig.run(day).await;
        equals_a_rebuild(&rig, day).await;
    }
    let spans = "SELECT countIf(t_to = t_from) > 0, countIf(target != toFixedString('', 32)) > 20 FROM list_span FINAL";
    assert_eq!(
        rig.read(spans).await,
        ["1 1"],
        "the versions meet the cases"
    );

    let before = rows(&rig, LISTS[0]).await;
    prune_before(&rig, "2026-11").await;
    let ended = trigger(&rig, D + 3).await.unwrap().ended;
    for table in LISTS {
        assert!(ended.iter().any(|ended| ended.table == table), "{ended:?}");
    }
    assert_ne!(rows(&rig, LISTS[0]).await, before);
    rig.write(&versions(&mut numbers, D + 4, 14)).await;
    rig.run(D + 4).await;
    equals_a_rebuild(&rig, D + 4).await;
}
