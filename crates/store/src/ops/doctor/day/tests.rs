use std::collections::BTreeMap;

use proptest::prelude::*;

use super::{Span, date, memory, pack};

/// Ranges `[lo, hi]` cover `[from, to]`, each value once.
fn covers(mut ranges: Vec<(u128, u128)>, from: u128, to: u128) {
    ranges.sort_unstable();
    let mut next = Some(from);
    for (lo, hi) in ranges {
        assert_eq!(Some(lo), next, "a gap or an overlap before {lo}");
        assert!(lo <= hi);
        next = hi.checked_add(1);
    }
    assert_eq!(next, to.checked_add(1), "the end is not covered");
}

/// The place of a key of the group `group`: any place, the seconds of one day, the ids of one second, ids of it that
/// share 6 bytes, or one place, so that the split goes to each depth.
fn place(group: u8, bits: u128) -> u128 {
    const SECOND: u128 = 1_800_000_000;
    match group {
        0 => bits,
        1 => (SECOND + (bits >> 64) % 86_400) << 64 | bits & u128::from(u64::MAX),
        2 => SECOND << 64 | bits >> 64,
        3 => SECOND << 64 | 0x0123_4567_89ab << 16 | bits >> 112,
        _ => SECOND << 64 | 0x1234_5678_9abc_def0,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // Property (hostile input: any `created_at`, many events in one second, ids that share 6 or 8 bytes): the split
    // of the keys into parts, followed from all keys down to buckets of one place, gives parts that cover every
    // place once, so a key that comes after the count is read too; at each step the parts and the spans counted
    // again cover the span; a span counted again holds more than `most` rows; and each part holds at most `most`
    // rows, or rows of one place only, which no smaller bucket can split. Source of truth: the rows of each range
    // counted here from the places one by one, not from the buckets.
    #[test]
    fn parts_cover_every_id_once(
        keys in prop::collection::vec((0u8..5, any::<u128>(), 1u64..5), 0..400),
        most in 1u64..60,
    ) {
        let keys: Vec<(u128, u64)> = keys.into_iter().map(|(g, b, n)| (place(g, b), n)).collect();
        let rows = |lo: u128, hi: u128| -> u64 {
            keys.iter().filter(|(v, _)| (lo..=hi).contains(v)).map(|(_, n)| n).sum()
        };
        let mut parts = Vec::new();
        let mut todo = vec![Span::ALL];
        while let Some(span) = todo.pop() {
            let mut buckets = BTreeMap::new();
            for (v, n) in keys.iter().filter(|(v, _)| (span.lo..=span.hi()).contains(v)) {
                *buckets.entry(u16::try_from(v >> span.shift & 0xffff).unwrap()).or_insert(0) += n;
            }
            let (whole, deeper) = pack(span, &buckets.into_iter().collect::<Vec<_>>(), most);
            covers(
                whole.iter().copied().chain(deeper.iter().map(|d| (d.lo, d.hi()))).collect(),
                span.lo,
                span.hi(),
            );
            for d in &deeper {
                prop_assert!(rows(d.lo, d.hi()) > most, "{d:?}");
            }
            parts.extend(whole);
            todo.extend(deeper);
        }
        covers(parts.clone(), 0, u128::MAX);
        for (lo, hi) in parts {
            let values: Vec<u128> = keys.iter().map(|(v, _)| *v).filter(|v| (lo..=hi).contains(v)).collect();
            prop_assert!(
                rows(lo, hi) <= most || values.iter().all(|v| *v == values[0]),
                "part [{lo}, {hi}]: {} rows",
                rows(lo, hi)
            );
        }
    }
}

// Property: the memory limit of a check is min(8 GB, share / 2), 8 GB with no share, and never 0, which ClickHouse
// reads as no limit. Source of truth: the rule of docs/spec/data.md#write-chain; the share of `"3GB"` of
// docs/spec/config.md#shares, 1.43 GB; `max_memory_usage` in the ClickHouse settings documentation ("0 means
// unlimited").
#[test]
fn memory_of_a_check() {
    assert_eq!(memory(None), 8_000_000_000);
    assert_eq!(memory(Some(0)), 1);
    assert_eq!(memory(Some(1)), 1);
    assert_eq!(memory(Some(1_434_299_809)), 717_149_904);
    assert_eq!(memory(Some(15_999_999_998)), 7_999_999_999);
    assert_eq!(memory(Some(16_000_000_002)), 8_000_000_000);
    assert_eq!(memory(Some(u64::MAX)), 8_000_000_000);
}

// Property: an insert day prints as its UTC date. Source of truth: `date -u -d @<d * 86400>` of GNU date.
#[test]
fn date_of_an_insert_day() {
    assert_eq!(date(0), "1970-01-01");
    assert_eq!(date(20_796), "2026-12-09");
    assert_eq!(date(19_782), "2024-02-29");
    assert_eq!(date(11_016), "2000-02-29");
}
