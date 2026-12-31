use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};

use super::*;

const DAY: u64 = 86_400;
/// The second of the reads.
const NOW: u64 = 1_000 * DAY;

/// What the rows say with kind 7 at `skip`: of each relay its last read, and its stretches by way and kinds.
fn at(relays: &[(u64, &[(u8, &[u16], Range)])]) -> CoverageAt {
    let policy = KindPolicy::new(&[(Selector::Kind(Kind(7)), Level::Skip)], Level::Full).unwrap();
    let mut of = CoverageAt {
        at_ms: i64::try_from(NOW * 1000).unwrap() + 500,
        asked: Some(Asked { since: 0, policy }),
        ..CoverageAt::default()
    };
    for (canonical, (read_ms, stretches)) in (1..).zip(relays) {
        let part = |method, kinds, windows: &[Range], read_ms| Part {
            canonical,
            access: 1,
            method,
            kinds,
            starts: windows.iter().map(|w| w.0).collect(),
            ends: windows.iter().map(|w| w.1).collect(),
            read_ms,
        };
        for (method, kinds, window) in *stretches {
            let kinds = match kinds {
                [] => KindRuns::all(),
                kinds => kinds.iter().copied().map(Kind).collect(),
            };
            of.add(part(*method, kinds, &[*window], 0));
        }
        of.add(part(0, [].into_iter().collect(), &[], *read_ms));
    }
    of
}

/// The relays collected and covered.
fn of(at: &CoverageAt, time: (u64, u64), kinds: &[u16]) -> Option<(u64, u64)> {
    let covered = at.covered(time, kinds, None)?;
    Some((covered.relays_collected, covered.relays_covered))
}

// Property: a relay covers a time when the readings of one method got through 90% of it, each of them for all the kinds that
// are asked: two methods with a half each do not, and a reading of kind 1 says nothing of every kind or of kind 6. A time
// before the first event counts as read, as the relay was asked. Source of truth: the stretches written here.
#[test]
fn covered_by_one_method_and_all_kinds() {
    let whole = (0, 100 * DAY);
    let read = NOW * 1000;
    let says = at(&[
        (read, &[(2, &[], whole)]),
        (read, &[(2, &[1], whole)]),
        (
            read,
            &[(2, &[], (0, 50 * DAY)), (3, &[], (50 * DAY, 100 * DAY))],
        ),
        (
            read,
            &[(2, &[], (0, 50 * DAY)), (2, &[1], (50 * DAY, 90 * DAY))],
        ),
        (read, &[(2, &[1, 6], (0, 90 * DAY - 1))]),
        (read, &[]),
    ]);
    let time = (0, 100 * DAY - 1);
    assert_eq!(of(&says, time, &[]), Some((6, 1)));
    assert_eq!(of(&says, time, &[1]), Some((6, 3)));
    assert_eq!(of(&says, time, &[1, 6]), Some((6, 1)));
    // of a kind that history does not ask nothing is known, and beside another one it is left out
    assert_eq!(of(&says, time, &[7]), None);
    assert_eq!(of(&says, time, &[7, 1]), Some((6, 3)));
    // relays give a gift wrap to its party alone
    assert_eq!(of(&says, time, &[1059]), Some((6, 0)));
    assert_eq!(says.covered(time, &[1], Some(2)).unwrap().relays_covered, 1);
}

// Property: a relay is one of the collected when it was read since the time began, with the 15 minutes that the row of a
// live reading can be late; what was read in the middle of a second answers a time that began before that second, and none
// that begins with it or after it. Source of truth: the instants written here.
#[test]
fn a_time_counts_the_relays_that_were_read_since() {
    let late = 15 * 60;
    let says = at(&[
        ((NOW - DAY) * 1000, &[(2, &[], (0, NOW))]),
        ((NOW - DAY - late) * 1000 - 1, &[(2, &[], (0, NOW))]),
        ((NOW - DAY - late) * 1000, &[]),
    ]);
    assert_eq!(of(&says, (NOW - DAY, u64::MAX), &[]), Some((2, 1)));
    for (since, is_known) in [(NOW - 1, true), (NOW, false), (u64::MAX, false)] {
        assert_eq!(says.is_after(since), is_known, "{since}");
        assert_eq!(
            of(&says, (since, u64::MAX), &[]).is_some(),
            is_known,
            "{since}"
        );
    }
    assert_eq!(of(&CoverageAt::default(), (0, 1), &[]), None);
}
