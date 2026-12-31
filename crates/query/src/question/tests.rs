#![allow(clippy::unwrap_used)]

use bigbrotr_core::questions::QUESTIONS;

use super::*;

/// The closed day 2026-12-09.
const D: u16 = 20_796;

fn asked(given: &str) -> Asked {
    let pairs = given.split('&').filter_map(|pair| pair.split_once('='));
    let given = pairs.map(|(name, value)| (name.to_owned(), value.to_owned()));
    super::read(QUESTIONS[0], &given.collect::<Vec<_>>()).unwrap()
}

fn day(day: u16) -> Date {
    Date::from_days(day.into())
}

/// What stands is counted to the day `counted`, of an installation that listens since the day `began`.
fn found(counted: Option<u16>, as_of: u16, began: impl Into<Option<u16>>) -> Read {
    Read {
        stands: counted.map(|day| Stands {
            day,
            map: 1,
            rule: 1,
            name: 1,
        }),
        as_of: day(as_of),
        beside: Beside {
            began: began.into(),
            ..Beside::default()
        },
        not_recorded: Vec::new(),
        is_collected: true,
        counting: None,
        source: Source::default(),
    }
}

/// Unknown is not zero: an answer with no row says which of the reasons it is. An event has 7 days to come to other relays, so
/// the first one counts on the 8th day after the start.
#[test]
fn no_row_has_its_reason() {
    let not_yet = |first: Option<u16>| WhyNone::NotCountedYet {
        first_day: first.map(|first| day(first).to_string()),
    };
    let lost = Read {
        not_recorded: vec!["2026-12".to_owned()],
        ..found(Some(D), D, D - 365)
    };
    let not_here = Read {
        is_collected: false,
        ..found(Some(D), D, D - 365)
    };
    for (read, why) in [
        (found(None, D, None), not_yet(None)),
        (found(None, D, D - 3), not_yet(Some(D + 5))),
        (found(None, D, D - 8), not_yet(Some(D))),
        // Counted again from the start, and nobody knows when it ends.
        (found(None, D, D - 9), not_yet(None)),
        (found(Some(D), D, D - 3), not_yet(Some(D + 5))),
        (found(Some(D + 5), D, D - 3), not_yet(Some(D + 5))),
        (found(Some(D), D, D - 8), WhyNone::NothingFound),
        (lost, WhyNone::NotRecorded),
        (not_here, WhyNone::NotCollected),
    ] {
        let (answer, _) = frame(QUESTIONS[0], &asked(""), read).unwrap();
        assert_eq!(answer.why_none, Some(why));
    }
}

/// A walk goes on with its own request and its own numbers alone, also when a day more has closed since.
#[test]
fn a_cursor_is_of_one_request_and_one_count() {
    let requests = [
        "",
        "sort=events",
        "kinds=1",
        "kinds=1,7",
        "month=2026-11",
        "since=2026-11",
    ];
    let frame = |given: &str, name: u64, after: Option<After>| {
        let mut read = found(Some(D), D, D - 365);
        read.stands.as_mut().unwrap().name = name;
        let asked = Asked {
            after,
            ..asked(given)
        };
        super::frame(QUESTIONS[0], &asked, read)
    };
    for given in requests {
        let (_, counted) = frame(given, 1, None).unwrap();
        let counted = counted.unwrap();
        let after = After {
            as_of: counted.as_of,
            rows: 25,
            of: counted.of,
        };
        for other in requests {
            for name in [1, 2] {
                let goes_on = frame(other, name, Some(after)).is_ok();
                assert_eq!(goes_on, (other, name) == (given, 1), "{given} {other}");
            }
        }
        let next = Asked {
            after: Some(after),
            ..asked(given)
        };
        assert_eq!(day_of(&next, day(D + 1)).unwrap(), day(D));
        assert!(day_of(&next, day(D - 1)).is_err());
    }
}
