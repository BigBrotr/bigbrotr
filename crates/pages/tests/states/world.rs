//! What the made answers of all places share: relays and pubkeys with invented names, counts over six years.

use bigbrotr_core::time::Date;
use bigbrotr_pages::list::List;
use bigbrotr_pages::page::Step;
use bigbrotr_pages::say::Unit;
use bigbrotr_pages::shape::*;
use bigbrotr_pages::things::{Names, RelayState, Standing};

pub(crate) use super::{NOW, hex};

pub(crate) const DAY: u64 = 86_400;
const PEOPLE: [&str; 9] = [
    "Marta Quill",
    "Jun Halloway",
    "Oren Vale",
    "Sunniva Dahl",
    "Amina Croft",
    "Teodor Lisk",
    "Petra Nyman",
    "Lamplight Pay",
    "Matthis Orrin",
];

pub(crate) fn names() -> Names {
    PEOPLE
        .iter()
        .map(|name| (hex(name), (*name).to_owned()))
        .collect()
}

pub(crate) fn url(name: &str) -> String {
    format!("wss://{name}.example")
}

/// The last day that is counted: 30 December 2026.
pub(crate) fn yesterday() -> Date {
    Date::new(2026, 12, 30).unwrap()
}

/// The first rows of a list of `total`.
pub(crate) fn list<T>(total: u64, rows: Vec<T>) -> List<T> {
    let shown = u64::try_from(rows.len()).unwrap();
    let next = (total > shown).then(|| format!("c{shown}"));
    List {
        approximate: false,
        total: Some(total),
        first: 1,
        rows,
        next,
    }
}

pub(crate) fn now(state: RelayState) -> Standing {
    let since = match state {
        RelayState::NoAnswer => Some(NOW - 28 * DAY),
        RelayState::Refuses => Some(NOW - 3 * DAY),
        _ => None,
    };
    Standing { state, since }
}

/// 90 days; those of `bad` without an answer, those of `gap` not checked.
pub(crate) fn days(bad: &[usize], gap: &[usize]) -> Vec<Option<bool>> {
    let day = |i| (!gap.contains(&i)).then(|| !bad.contains(&i));
    (0..90).map(day).collect()
}

fn wave(i: usize) -> f64 {
    let i = f64::from(u32::try_from(i).unwrap());
    (0.04 + 0.96 * (i / 71.0).powf(1.4)) * (1.0 + 0.09 * (i * 1.7).sin())
}

/// `count` over the 72 months up to December 2026, now `now`; no data before the month `from`.
pub(crate) fn course(count: Count, now: f64, before: f64, from: usize) -> Course {
    let values = (0..72).map(|i| {
        let value = now
            * if count.unit == Unit::Count {
                wave(i)
            } else {
                0.7 + 0.3 * wave(i)
            };
        (i >= from).then_some(if i == 71 { now } else { value })
    });
    Course {
        count,
        now: Some(Moved::new(now, before)),
        values: values.collect(),
    }
}

pub(crate) fn months(counts: Vec<Course>) -> OverTime {
    OverTime {
        start: Date::new(2021, 1, 1).unwrap(),
        step: Step::Month,
        open: true,
        counts,
        read_from: Some(ReadFrom {
            relays: 1_307,
            of: 1_531,
            share_of_events: 0.66,
        }),
    }
}

/// Each of the last 90 days.
pub(crate) fn by_day(count: Count, now: f64) -> OverTime {
    let values = (0..90).map(|i| (i != 67).then(|| now * (0.8 + 0.2 * wave(i % 72))));
    OverTime {
        start: yesterday().days_ago(89),
        step: Step::Day,
        open: false,
        counts: vec![Course {
            count,
            now: Some(Moved { now, before: None }),
            values: values.collect(),
        }],
        read_from: None,
    }
}

pub(crate) fn kinds(rows: &[(u16, u64)], others: (u64, u64), all: u64) -> Counts {
    let rows = rows.iter().map(|(kind, n)| (Thing::Kind(*kind), *n));
    let others = (others.0 > 0).then_some((Thing::Others(others.0), others.1));
    Counts::parts(EVENTS, rows.chain(others).collect(), all)
}

pub(crate) fn pubkeys(count: Count, rows: &[(&str, u64)], others: (u64, u64), all: u64) -> Counts {
    let rows = rows.iter().map(|(name, n)| (Thing::Pubkey(hex(name)), *n));
    let others = (others.0 > 0).then_some((Thing::Others(others.0), others.1));
    Counts {
        total: u64::try_from(rows.len()).unwrap() + others.as_ref().map_or(0, |_| 0),
        ..Counts::parts(count, rows.chain(others).collect(), all)
    }
}

pub(crate) fn relays(count: Count, rows: &[(&str, u64)], all: u64) -> Counts {
    let rows = rows.iter().map(|(name, n)| (Thing::Relay(url(name)), *n));
    Counts::parts(count, rows.collect(), all)
}

pub(crate) fn words(count: Count, rows: &[(&'static str, u64)], all: u64) -> Counts {
    let rows = rows.iter().map(|(words, n)| (Thing::Word(words), *n));
    Counts::parts(count, rows.collect(), all)
}

/// Steps of a number; the last one is open.
pub(crate) fn steps(count: Count, unit: Unit, rows: &[(u64, u64, u64)], all: u64) -> Counts {
    let to = |to: u64| (to != u64::MAX).then_some(to);
    let rows = rows
        .iter()
        .map(|(from, end, n)| (Thing::Range(Some(*from), to(*end), unit), *n));
    Counts::parts(count, rows.collect(), all)
}
