//! Property: the failure ladder and the violation wait of docs/spec/collect.md#backoff. A failure in the first hour
//! of a run waits 2 s, doubling up to 15 min; from 1 h to 24 h it waits 1 h; from 24 h, 6 h. A violation waits
//! 15 min, doubling up to 24 h. Every wait is within ±20% of its value, and the spread bounds are exact.
//! Source of truth: the rows and start values of those tables, written here as seconds by hand, one case each.

use std::time::Duration;

use bigbrotr_core::refusal::SPREAD_PERMILLE;
use bigbrotr_core::retry::{failing_for, failure, violation};

const S: u64 = 1;
const MIN: u64 = 60;
const H: u64 = 3_600;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

#[test]
fn failure_ladder_table() {
    // (failures in the run, time since the first, wait in seconds)
    let rows: [(u32, u64, u64); 22] = [
        (0, 0, 2 * S),
        (1, 0, 2 * S),
        (2, 2, 4 * S),
        (3, 6, 8 * S),
        (4, 14, 16 * S),
        (5, 30, 32 * S),
        (6, 62, 64 * S),
        (7, 126, 128 * S),
        (8, 254, 256 * S),
        (9, 510, 512 * S),
        (10, 1_022, 15 * MIN),
        (11, 1_922, 15 * MIN),
        (13, H - 1, 15 * MIN),
        (u32::MAX, 0, 15 * MIN),
        (14, H, H),
        (15, 2 * H, H),
        (37, 24 * H - 1, H),
        (38, 24 * H, 6 * H),
        (39, 30 * H, 6 * H),
        (u32::MAX, 7 * 24 * H, 6 * H),
        // The count does not matter after the first hour: the time does.
        (1, H, H),
        (1, 24 * H, 6 * H),
    ];
    for (n, since, want) in rows {
        assert_eq!(
            failure(n, secs(since), 0),
            secs(want),
            "n {n}, since {since}"
        );
    }
}

#[test]
fn violation_ladder_table() {
    let rows: [(u32, u64); 9] = [
        (0, 15 * MIN),
        (1, 15 * MIN),
        (2, 30 * MIN),
        (3, H),
        (4, 2 * H),
        (5, 4 * H),
        (6, 8 * H),
        (7, 16 * H),
        (8, 24 * H),
    ];
    for (n, want) in rows {
        assert_eq!(violation(n, 0), secs(want), "n {n}");
    }
    assert_eq!(violation(u32::MAX, 0), secs(24 * H));
}

#[test]
fn spread_is_twenty_percent() {
    assert_eq!(SPREAD_PERMILLE, 200);
    // 15 min ± 20% = 720 s to 1,080 s; a spread outside ±200 is clamped.
    assert_eq!(failure(10, secs(0), 200), secs(1_080));
    assert_eq!(failure(10, secs(0), -200), secs(720));
    assert_eq!(failure(10, secs(0), 5_000), secs(1_080));
    assert_eq!(failure(10, secs(0), i32::MIN), secs(720));
    // 2 s + 10% = 2.2 s: the spread keeps milliseconds.
    assert_eq!(failure(1, secs(0), 100), Duration::from_millis(2_200));
    assert_eq!(violation(1, -200), secs(720));
    assert_eq!(violation(8, 200), secs(24 * H * 6 / 5));
    for spread in -200..=200 {
        let w = failure(14, secs(H), spread).as_millis();
        assert!((2_880_000..=4_320_000).contains(&w), "{spread}: {w}");
    }
}

/// Property: the length of a run of which only the count of failures is known, as after a restart of collect: the sum
/// of its waits by the ladder without spread, and 24 h at most, from which every wait is 6 h. Source of truth: the
/// ladder of docs/spec/collect.md#backoff, summed here by hand: 2, 4, … 512 s, then 15 min up to 1 h, then 1 h.
#[test]
fn a_run_known_by_its_count() {
    let hour = H;
    for (failures, s) in [
        (0, 0),
        (1, 2),
        (2, 6),
        (9, 1_022),
        (10, 1_922),
        (11, 2_822),
        (12, 3_722),
        (13, 3_722 + hour),
        (34, 3_722 + 22 * hour),
        (35, 24 * hour),
        (u32::MAX, 24 * hour),
    ] {
        assert_eq!(failing_for(failures), secs(s), "{failures}");
    }
}
