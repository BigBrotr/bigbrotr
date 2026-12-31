use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};

use super::*;

const DAY: u64 = 86_400;
/// The second of the reads.
const NOW: u64 = 1_000 * DAY;

/// The kinds of a stretch, and its time.
type Stretch<'a> = (&'a [u16], Range);

/// What the rows say with kind 7 at `skip`: of each relay its last read, and its stretches by kinds.
fn at(relays: &[(u64, &[Stretch<'_>])]) -> CoverageAt {
    let policy = KindPolicy::new(&[(Selector::Kind(Kind(7)), Level::Skip)], Level::Full).unwrap();
    let mut of = CoverageAt {
        at_ms: i64::try_from(NOW * 1000).unwrap() + 500,
        asked: Some(Asked { since: 0, policy }),
        ..CoverageAt::default()
    };
    for (canonical, (read_ms, stretches)) in (1..).zip(relays) {
        let part = |kinds, windows: &[Range], read_ms| Part {
            canonical,
            kinds,
            starts: windows.iter().map(|w| w.0).collect(),
            ends: windows.iter().map(|w| w.1).collect(),
            read_ms,
        };
        for (kinds, window) in *stretches {
            let kinds = match kinds {
                [] => KindRuns::all(),
                kinds => kinds.iter().copied().map(Kind).collect(),
            };
            of.add(part(kinds, &[*window], 0));
        }
        of.add(part([].into_iter().collect(), &[], *read_ms));
    }
    of
}

/// The relays collected and covered.
fn of(at: &CoverageAt, time: (u64, u64), kinds: &[u16]) -> Option<(u64, u64)> {
    let covered = at.covered(time, kinds, None)?;
    Some((covered.relays_collected, covered.relays_covered))
}

// Property: a relay covers a time when its readings together got through 90% of it, also when each of them read one half,
// and each for all the kinds that are asked: a reading of kind 1 says nothing of every kind or of kind 6. Source of truth:
// the stretches written here.
#[test]
fn readings_of_all_the_kinds_cover_a_time_together() {
    let whole = (0, 100 * DAY);
    let read = NOW * 1000;
    let says = at(&[
        (read, &[(&[], whole)]),
        (read, &[(&[1], whole)]),
        (read, &[(&[], (0, 50 * DAY)), (&[1], (50 * DAY, 90 * DAY))]),
        (read, &[(&[1, 6], (0, 90 * DAY - 1))]),
        (read, &[(&[], (0, 50 * DAY)), (&[], (50 * DAY, 100 * DAY))]),
        (read, &[]),
    ]);
    let time = (0, 100 * DAY - 1);
    assert_eq!(of(&says, time, &[]), Some((6, 2)));
    assert_eq!(of(&says, time, &[1]), Some((6, 4)));
    assert_eq!(of(&says, time, &[1, 6]), Some((6, 2)));
    // of a kind that history does not ask nothing is known, and beside another one it is left out
    assert_eq!(of(&says, time, &[7]), None);
    assert_eq!(of(&says, time, &[7, 1]), Some((6, 4)));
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
        ((NOW - DAY) * 1000, &[(&[], (0, NOW))]),
        ((NOW - DAY - late) * 1000 - 1, &[(&[], (0, NOW))]),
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
