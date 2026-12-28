//! A page of the live tail of the archive relay (docs/spec/api.md#archive-relay): what a relay serves of the next rows of
//! the epochs of one lane. It takes the same few statements whatever its events are, so the tail follows what arrives.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::iter;
use std::time::Instant;

use super::super::estimate::PARTS;
use super::super::marks::winners;
use super::super::{
    Body, IN_ORDER, Item, OF_BODY, Reads, bodies_of, by_month, join, of_keys, one_of,
};
use super::{Arrival, At, Conditions, decided, is_one, whole_groups};
use crate::coverage::DAY_S;
use crate::filter::Filter;
use crate::live::{Position, ROWS};
use crate::slice::Span;
use crate::{ReadError, TooBroad};

/// The rows of one run in the read of the bodies by their authors (start value): neighbours in the key of the table, as
/// those of `body_reads`.
const RUN: usize = 50;
/// An event is new while its epoch began less than this after its time (start value). A large part has the times of hours
/// in each granule, so the time of an older event picks many.
const NEW_S: u64 = 3_600;
/// The same after a refusal (start value): a large part that was merged just now has the times of the last hour too, but
/// not those of the minutes that its merge took.
const NEWEST_S: u64 = 300;
/// The most rows of `events` that a read by the times of new events takes (start value): about where one by the authors
/// takes as long.
const BY_TIME: u64 = 4_000_000;
/// The same for each new event of a walk by arrival, which has an estimate: its limit is that of a page of 500.
const OF_NEW: u64 = BY_TIME / 500;
/// The rows that each old event of the page adds to that limit (start value): a granule in each of 100 parts.
const BY_AUTHOR: u64 = 100 * OF_BODY;

/// How the engine finds bodies.
#[derive(Clone, Copy)]
pub(super) enum By {
    /// By the index `created_at_mm`: new events are in the newest parts, and in few granules of the others.
    Time,
    /// By the key too, as old events are anywhere in the parts of their time. The engine holds each author against each
    /// part, which takes longer than the read of new events.
    Author,
}

pub(super) fn is_new(r: &Arrival, new_s: u64) -> bool {
    r.created_at.saturating_add(new_s) > r.epoch / 1_000
}

/// The border of the next try, after the engine refused the one at `new_s`: a smaller one when it leaves some events new,
/// and fewer. Else `None`: a statement with the same new ones would be refused again, so all go by their authors.
fn smaller(rows: &[Arrival], new_s: u64) -> Option<u64> {
    let new = |new_s| rows.iter().filter(|r| is_new(r, new_s)).count();
    (1..new(new_s)).contains(&new(NEWEST_S)).then_some(NEWEST_S)
}

/// The read of the bodies of `rows` that are stored `full`, in the order of `rows`, up to `room` bytes. Those that share
/// the first 8 bytes of their ids stay together, for a position is behind such a group. `new_s`: the border of
/// the new ones, which are found by their times; the others are found by their authors, and with `None` all.
fn full(rows: &[Arrival], new_s: Option<u64>, room: u64) -> String {
    let ids = join(rows.iter().map(|r| format!("unhex('{}')", r.idp)));
    let (by_time, mut by_key): (Vec<&Arrival>, Vec<&Arrival>) = rows
        .iter()
        .partition(|r| new_s.is_some_and(|new_s| is_new(r, new_s)));
    // The authors of a run are held against each part that has one of its times, so each run has those of one time.
    by_key.sort_by_key(|r| (r.created_at / DAY_S, r.kind, &r.pk));
    let by_time = by_time.chunks(rows.len()).map(|rows| run(rows, By::Time));
    let by_key = by_month(&by_key, RUN, |r| r.created_at);
    let by_key = by_key.into_iter().map(|rows| run(rows, By::Author));
    bodies_of::<Body>(by_time.chain(by_key), "e.level = 'full'", Some(ids), room)
}

/// The conditions of the bodies of `rows`: the ids decide. The key has one for each kind, because the engine takes longer
/// to plan one for each body than to read them.
pub(super) fn run(rows: &[&Arrival], by: By) -> String {
    let of_row = |r: &&Arrival| format!("({}, unhex('{}'))", r.created_at, r.idp);
    let bodies = join(rows.iter().map(of_row));
    let mut times: Vec<u64> = rows.iter().map(|r| r.created_at).collect();
    times.sort_unstable();
    times.dedup();
    let mut kinds: BTreeMap<u16, BTreeSet<&str>> = BTreeMap::new();
    for r in rows {
        kinds.entry(r.kind).or_default().insert(&r.pk);
    }
    let of_kind = |(kind, authors): (&u16, &BTreeSet<&str>)| {
        let of = |pk: &&str| format!("startsWith(e.pubkey, unhex('{pk}'))");
        let authors: Vec<String> = authors.iter().map(of).collect();
        format!("(e.kind = {kind} AND ({}))", authors.join(" OR "))
    };
    let key = match by {
        By::Time => format!("e.kind IN ({})", join(kinds.keys())),
        By::Author => kinds.iter().map(of_kind).collect::<Vec<_>>().join(" OR "),
    };
    format!(
        "PREWHERE {} AND (e.created_at, substring(e.id, 1, 8)) IN ({bodies}) WHERE {key}",
        one_of("e.created_at", &times)
    )
}

/// How many rows the next try has, after `e` ended the read of the bodies of the first `n`: a page that is over a limit of
/// the engine is over it at each try, so the first half of them. `None`: with no fewer, or after any other error.
fn fewer(rows: &[Arrival], n: usize, e: &ReadError) -> Option<usize> {
    let half = whole_groups(rows, (n / 2).max(1), is_one);
    (matches!(e, ReadError::QueryTooBroad { .. }) && half < n).then_some(half)
}

impl Reads<'_> {
    /// The border of the new ones of `rows` (`full`) with which a walk reads them by their times: the first one whose estimate
    /// is few rows for each, and fits beside the reads by keys of `rows`, which take `by_keys` rows of one part. `None`: it
    /// reads all by their keys, also after a refusal (`makes_again`).
    pub(super) async fn border(
        &self,
        f: &Filter,
        rows: &[Arrival],
        by_keys: u64,
    ) -> Result<Option<u64>, ReadError> {
        let mut next = Some(NEW_S);
        while let Some(new_s) = next {
            let new: Vec<&Arrival> = rows.iter().filter(|r| is_new(r, new_s)).collect();
            if new.is_empty() || !self.is_small(by_keys) {
                return Ok(None);
            }
            let sql = bodies_of::<Body>(iter::once(run(&new, By::Time)), "1", None, 0);
            let few = |rows: u64| {
                rows <= of_keys(new.len(), OF_NEW) && self.is_small(by_keys + rows.div_ceil(PARTS))
            };
            if self.estimated(&sql, f).await?.is_some_and(few) {
                return Ok(next);
            }
            next = smaller(rows, new_s);
        }
        Ok(None)
    }

    /// The events of the `epochs` of a lane after `after` that a relay serves, those created at `since` or later, each
    /// once and in the order of their arrival, and the position that the page reached: the end of the epochs when no row
    /// is left. They have at most the bytes of a page, or are one event.
    pub(crate) async fn tail(
        mut self,
        since: Option<u64>,
        epochs: &[u64],
        after: Position,
    ) -> Result<(Vec<Body>, Position), ReadError> {
        let (before, _) = self.kept_arrivals(Some(after.key.at)).await?;
        let (Some(from), Some(last)) = (At::after(after.key), epochs.last()) else {
            return Ok((Vec::new(), after));
        };
        if from.epoch > *last {
            return Ok((Vec::new(), after));
        }
        let to = At {
            epoch: *last,
            id8: u64::MAX,
        };
        let f = &Filter {
            since,
            ..Filter::default()
        };
        let mut c = Conditions::new(f, &HashSet::new(), None);
        c.sql.push_str(&format!(" AND {}", one_of("epoch", epochs)));
        let sql = c.oldest(&Span { from, to }, after.rows, self.q.settings(IN_ORDER));
        let rows: Vec<Arrival> = self.fetch(&sql, f).await?;
        self.q.missed(&before).await?;
        if rows.is_empty() {
            return Ok((Vec::new(), Position::new(to.end())));
        }

        let room = self.room();
        let (mut n, mut new_s) = (rows.len(), Some(NEW_S));
        let budget = self.budget;
        // No estimate: it would plan the read a second time. The engine refuses a statement over its rows before it reads,
        // and ends one over its time or the memory of its user.
        let mut bodies: Vec<Body> = loop {
            self.deadline = Instant::now() + budget.max_time;
            if let Some(new_s) = new_s {
                let old = rows[..n].iter().filter(|r| !is_new(r, new_s));
                let max = BY_TIME + old.map(|_| BY_AUTHOR).sum::<u64>();
                self.budget.max_rows_to_read = budget.max_rows_to_read.min(max);
            }
            let read = self.fetch(&full(&rows[..n], new_s, room), f).await;
            self.budget = budget;
            match read {
                Ok(bodies) => break bodies,
                Err(ReadError::QueryTooBroad {
                    cause: TooBroad::RowLimit(_),
                    ..
                }) if new_s.is_some() => new_s = new_s.and_then(|new_s| smaller(&rows[..n], new_s)),
                Err(e) => n = fewer(&rows, n, &e).ok_or(e)?,
            }
        };
        // After a page that a limit ended, twice its rows would end the next one too.
        let growth = if n < rows.len() { 1 } else { 2 };
        // Its own time too: a page that the time ends here would be asked again without end.
        self.deadline = Instant::now() + self.budget.max_time;
        n = decided(&rows, n, &bodies);
        let at = if n == rows.len() && n < after.rows {
            // the last row, and no other one waits
            Position::new(to.end())
        } else {
            // The bodies of the rows that have no room are read for nothing, so the next page does not ask for many more.
            Position {
                key: rows[n - 1].at().end(),
                rows: (growth * n).min(ROWS),
            }
        };

        let versions = winners(bodies.iter().filter_map(|b| b.version()));
        let winners = self.winners(f, &versions).await?;
        bodies.retain(|b| b.version().is_none_or(|v| !v.is_replaced(&winners)));
        Ok((bodies, at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: an event is new while its epoch began less than an hour after its time, and each time that a row can have is
    // on one side of that border, the last one too. Source of truth: docs/spec/api.md#archive-relay ("The live tail"), and
    // the times written here.
    #[test]
    fn an_event_is_new_for_an_hour() {
        let now = 1_796_100_000;
        for (created_at, new) in [
            (0, false),
            (now - 3_600, false),
            (now - 3_599, true),
            (now + 86_400, true),
            (u64::MAX, true),
        ] {
            let row = Arrival {
                epoch: now * 1_000 + 999,
                idp: "00".repeat(8),
                kind: 1,
                created_at,
                pk: "00".repeat(4),
            };
            assert_eq!(is_new(&row, NEW_S), new, "{created_at}");
        }
    }

    // Property: after a refusal the events of the last minutes alone stay new, and none does when this leaves out no event
    // or each one, so no statement is asked twice. Source of truth: docs/spec/api.md#archive-relay ("The live tail"), and
    // the ages written here.
    #[test]
    fn a_refusal_makes_the_border_smaller() {
        const HOUR: u64 = 3_600;
        let row = |age: u64| Arrival {
            epoch: 1_796_100_000_000,
            idp: "00".repeat(8),
            kind: 1,
            created_at: 1_796_100_000 - age,
            pk: "00".repeat(4),
        };
        for (ages, new_s, next) in [
            (vec![0, 299, 300], HOUR, Some(300)),
            (vec![0, 600, 86_400], HOUR, Some(300)),
            (vec![0, 299], HOUR, None),
            (vec![0, 86_400], HOUR, None),
            (vec![300, 600], HOUR, None),
            (vec![0, 600], 300, None),
        ] {
            let rows: Vec<Arrival> = ages.iter().map(|age| row(*age)).collect();
            assert_eq!(smaller(&rows, new_s), next, "{ages:?} at {new_s}");
        }
    }

    // Property: a page that a limit of the engine ends, by the memory, the rows or the time, is asked again with fewer rows,
    // down to one position, whose rows stay together; any other error comes again as it is. Source of truth:
    // docs/spec/api.md#archive-relay ("The live tail"), and the positions written here.
    #[test]
    fn a_page_over_a_limit_gets_smaller() {
        let row = |epoch: u64| Arrival {
            epoch,
            idp: "00".repeat(8),
            kind: 1,
            created_at: 0,
            pk: "00".repeat(4),
        };
        let rows: Vec<Arrival> = [1, 1, 1, 2, 3, 4, 5, 6].map(row).into();
        let over = |cause| ReadError::QueryTooBroad {
            budget: None,
            cause,
            fix: Vec::new(),
            fits: None,
        };
        for cause in [
            TooBroad::Memory(None),
            TooBroad::RowLimit(None),
            TooBroad::Time(None),
        ] {
            let e = over(cause);
            for (n, next) in [(8, Some(4)), (4, Some(3)), (3, None)] {
                assert_eq!(fewer(&rows, n, &e), next);
            }
            assert_eq!(fewer(&rows[7..], 1, &e), None);
        }
        assert_eq!(
            fewer(&rows, 8, &ReadError::ArrivalNotKept { from: 1 }),
            None
        );
    }
}
