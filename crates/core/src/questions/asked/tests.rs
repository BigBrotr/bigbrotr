// Not every helper below is a #[test], where clippy.toml allows it.
#![allow(clippy::unwrap_used)]

use super::*;
use crate::questions::QUESTIONS;

fn asked(query: &str) -> Result<Asked, Vec<(String, String)>> {
    let pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    let given: Vec<_> = pairs
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    Asked::of(QUESTIONS[0], &given)
}

fn day(text: &str) -> Date {
    Date::parse_day(text).unwrap()
}

/// What a request leaves out is what a reader expects of it, over the turn of a year too.
#[test]
fn a_request_has_the_months_that_it_names() {
    let as_of = day("2027-01-03");
    for (query, since, until) in [
        ("", "2026-02-01", "2027-01-01"),
        ("month=2026-11", "2026-11-01", "2026-11-01"),
        ("since=2026-09", "2026-09-01", "2027-01-01"),
        ("until=2026-01", "2025-02-01", "2026-01-01"),
        ("since=all", "1970-01-01", "2027-01-01"),
        ("since=2026-12&until=2026-12", "2026-12-01", "2026-12-01"),
    ] {
        let months = asked(query).unwrap().months(as_of);
        assert_eq!(months, (day(since), day(until)), "{query}");
    }
}

/// A request that cannot be read says each name that is wrong, and answers nothing.
#[test]
fn a_wrong_value_is_named() {
    for (query, wrong) in [
        ("month=2026-13", "month"),
        ("month=2026-11-01", "month"),
        ("month=2150-01", "month"),
        ("month=1969-12", "month"),
        ("since=2026-12&until=2026-11", "since"),
        ("month=2026-11&since=2026-10", "month"),
        ("kinds=1&kinds=7", "kinds"),
        ("kinds=", "kinds"),
        ("kinds=1,65536", "kinds"),
        ("kinds=-1", "kinds"),
        ("as_of=2026-12", "as_of"),
        ("as_of=2026-02-30", "as_of"),
        ("sort=relays", "sort"),
        ("limit=0", "limit"),
        ("limit=501", "limit"),
        ("cursor=1", "cursor"),
        ("cursor=20796-5-g", "cursor"),
        ("cursor=99999-5-0", "cursor"),
        ("format=json", "format"),
        ("format=csv&limit=10", "limit"),
        ("relay=wss://relay.example.com", "relay"),
    ] {
        let errors = asked(query).unwrap_err();
        let names: Vec<&str> = errors.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, [wrong], "{query}");
    }
    assert_eq!(asked("month=x&limit=y").unwrap_err().len(), 2);
}

/// The line to cite gives the same rows on any later day: it names both months, each kind once, the order and the day.
#[test]
fn a_repeated_request_is_the_same() {
    let as_of = day("2026-12-30");
    for query in [
        "",
        "since=all",
        "month=2026-11&kinds=7,1,7",
        "since=2026-09&sort=events&limit=3",
    ] {
        let first = asked(query).unwrap();
        let again = first.repeated(QUESTIONS[0], as_of).into_iter();
        let again: Vec<_> = again
            .map(|(name, value)| (name.to_owned(), value))
            .collect();
        let again = Asked::of(QUESTIONS[0], &again).unwrap();
        assert_eq!(again.as_of, Some(as_of));
        let later = day("2027-03-01");
        assert_eq!(again.months(later), first.months(as_of), "{query}");
        assert_eq!(
            (&again.kinds, again.order.word),
            (&first.kinds, first.order.word),
            "{query}"
        );
    }
}

#[test]
fn a_cursor_reads_as_it_is_written() {
    let after = After {
        as_of: day("2026-12-09"),
        rows: u64::MAX,
        of: 0x00ab_0000_0000_0001,
    };
    let query = format!("cursor={after}");
    assert_eq!(asked(&query).unwrap().after, Some(after));
}

#[test]
fn the_example_of_a_question_can_be_asked() {
    for question in QUESTIONS {
        let words: Vec<&str> = question.example.split(' ').collect();
        let given = words.chunks(2).map(|pair| {
            let of = question
                .parameters()
                .find(|of| pair[0] == format!("--{}", of.flag));
            (of.unwrap().name.to_owned(), pair[1].to_owned())
        });
        Asked::of(question, &given.collect::<Vec<_>>()).unwrap();
    }
}
