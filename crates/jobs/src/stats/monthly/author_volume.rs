//! The two steps of a month of `author_volume_month` (docs/spec/statistics.md#author-volume-month): the events of each
//! author and kind go into a working table, and one statement counts the groups from it.

use super::Table;
use crate::Error;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{self, Cut, Job, Session, Statement, halves, in_parts};
use crate::stats::sql;

const WORK: &str = "author_month_work";

/// One part of step 1: the events of the kinds `first` to `last` of the authors `p` to `q`. No other cut is right: two
/// parts with events of one author and one kind would count that author twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    first: u16,
    last: u16,
    p: [u8; 32],
    q: [u8; 32],
}

impl Part {
    const ALL: Part = Part {
        first: 0,
        last: u16::MAX,
        p: [0; 32],
        q: [0xff; 32],
    };
}

/// The events of each kind of the month, in the order of the kinds.
type Events = [(u16, u64)];

/// Fills `<table>_next` with `month`, from the events up to the insert day `d`, in ranges of kinds with at most `k`
/// events. The working table is new before the first statement and after the last one.
pub(super) async fn fill(
    job: Job<'_>,
    session: &Session,
    table: Table,
    (month, d): (u32, u16),
    k: u64,
) -> Result<(), Error> {
    const KINDS: &str = "month_kinds";
    let params = [("m", month.into()), ("d", d.into())];
    let events: Vec<(u16, u64)> = run::rows(job, sql::load(KINDS)?, &params, KINDS).await?;
    session.prove().await?;
    place::renew(job.store, WORK).await?;
    let step = Statement {
        target: Target::Working(WORK),
        sql: sql::load(WORK)?,
        params: &params,
    };
    let bounds = |part: Part| {
        vec![
            ("first", part.first.into()),
            ("last", part.last.into()),
            ("p", hex::encode(part.p).into()),
            ("q", hex::encode(part.q).into()),
        ]
    };
    let smaller = async |part: Part| {
        if let Some(kinds) = cut_kinds(&events, part) {
            return Ok(kinds.to_vec());
        }
        const ENDS: &str = "author_ends";
        let params = [&params[..], &bounds(part)].concat();
        let halves = halves(job, ENDS, &params).await?;
        Ok(halves.map_or_else(Vec::new, |(q, p)| {
            vec![Part { q, ..part }, Part { p, ..part }]
        }))
    };
    for part in parts(&events, k) {
        let cut = |part| -> Cut<'_, Part> { Box::pin(smaller(part)) };
        in_parts(job, session, step, part, bounds, cut).await?;
    }
    run::statement(job, session, table.sql, &params, table.name).await?;
    session.prove().await?;
    place::renew(job.store, WORK).await
}

/// The kinds in ranges of at most `k` events. A kind above `k` is a range of its own. The ranges hold every kind, also one
/// that `events` lacks.
fn parts(events: &Events, k: u64) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut open = Part::ALL;
    let mut sum = 0_u64;
    for &(kind, n) in events {
        if sum > 0 && sum.saturating_add(n) > k {
            parts.push(Part {
                last: kind - 1,
                ..open
            });
            open.first = kind;
            sum = 0;
        }
        sum = sum.saturating_add(n);
    }
    parts.push(open);
    parts
}

/// The range of `part` in two, after the kind that brings the first one to half of its events. `None`: it is one kind.
fn cut_kinds(events: &Events, part: Part) -> Option<[Part; 2]> {
    let before = part.last.checked_sub(1).filter(|&b| b >= part.first)?;
    let inside = || {
        events
            .iter()
            .filter(|(kind, _)| (part.first..=part.last).contains(kind))
    };
    let half = inside().map(|(_, n)| n).sum::<u64>().div_ceil(2);
    let mut sum = 0;
    let at = inside()
        .find(|(_, n)| {
            sum += n;
            sum >= half
        })
        .map_or(before, |&(kind, _)| kind.min(before));
    Some([
        Part { last: at, ..part },
        Part {
            first: at + 1,
            ..part
        },
    ])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{Part, cut_kinds, parts};

    fn range(first: u16, last: u16) -> Part {
        Part {
            first,
            last,
            ..Part::ALL
        }
    }

    // Property: the ranges follow each other from the kind 0 to the last one, each with at most K events, but a kind above
    // K, which is alone; with no event, and at K itself, the month is one range. Source of truth: the counts written here.
    #[test]
    fn ranges_of_at_most_k_events() {
        const MAX: u16 = u16::MAX;
        assert_eq!(parts(&[], 5), [Part::ALL]);
        assert_eq!(parts(&[(0, 2), (1, 3)], 5), [Part::ALL]);
        let kinds = [(0, 2), (1, 9), (3, 1), (7, 4), (30_023, 1)];
        let expected = [
            range(0, 0),
            range(1, 2),
            range(3, 30_022),
            range(30_023, MAX),
        ];
        assert_eq!(parts(&kinds, 5), expected);
        let ends = [range(0, MAX - 1), range(MAX, MAX)];
        assert_eq!(parts(&[(0, 9), (MAX, 9)], 1), ends);
    }

    // Property: a cut gives two ranges that follow each other and hold every kind of the whole, each with about half of its
    // events; two cuts are enough to leave the one kind with events alone, and one kind has no cut. Source of truth: the
    // counts written here.
    #[test]
    fn kinds_are_cut_down_to_one() {
        const MAX: u16 = u16::MAX;
        let events = [(1, 90), (3, 1), (7, 60), (9, 30)];
        let cut = |first, last| cut_kinds(&events, range(first, last));
        assert_eq!(cut(0, MAX), Some([range(0, 3), range(4, MAX)]));
        assert_eq!(cut(4, MAX), Some([range(4, 7), range(8, MAX)]));
        assert_eq!(cut(0, 1), Some([range(0, 0), range(1, 1)]));
        assert_eq!(cut(4, 6), Some([range(4, 5), range(6, 6)]));
        let one = |first, last| cut_kinds(&[(7, 5)], range(first, last));
        assert_eq!(one(0, MAX), Some([range(0, 7), range(8, MAX)]));
        assert_eq!(one(0, 7), Some([range(0, 6), range(7, 7)]));
        assert_eq!(one(7, 7), None);
        assert_eq!(cut_kinds(&events, range(0, 0)), None);
    }
}
