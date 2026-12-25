//! A page of the live tail of the archive relay (docs/spec/api.md#archive-relay): what a relay serves of the next rows of
//! the epochs of one lane. It takes the same few statements whatever its events are, so the tail follows what arrives.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use super::super::marks::winners;
use super::super::{Body, IN_ORDER, ITEM_BYTES, Item, Reads, join, one_of, prefix, standing_of};
use super::{Arrival, At, Conditions, whole_groups};
use crate::ReadError;
use crate::filter::Filter;
use crate::live::{Position, ROWS};
use crate::slice::Span;

/// The rows of one run in the read of the bodies (start value): neighbours in the key of the table, as those of
/// `body_reads`.
const RUN: usize = 50;

/// The read of the bodies of `rows` that are stored `full`, in the order of `rows`, up to `room` bytes. Those that share
/// the first 8 bytes of their ids stay together, for a position is behind such a group.
fn full(rows: &[Arrival], room: u64) -> String {
    let ids = join(rows.iter().map(|r| format!("unhex('{}')", r.idp)));
    let mut by_key: Vec<&Arrival> = rows.iter().collect();
    by_key.sort_by(|a, b| (a.kind, &a.pk).cmp(&(b.kind, &b.pk)));
    format!(
        "WITH indexOf([{ids}], substring(e.id, 1, 8)) AS place SELECT {} FROM {} AS e WHERE e.level = 'full' \
         WINDOW w AS (ORDER BY place) QUALIFY sum(bytes + {ITEM_BYTES}) OVER w <= {room} OR rank() OVER w = 1 \
         ORDER BY place, id",
        Body::COLUMNS,
        standing_of(by_key.chunks(RUN).map(run))
    )
}

/// The conditions of the bodies of `rows`. The key has one for each kind, because the engine takes longer to plan one for
/// each body than to read them; the ids decide.
fn run(rows: &[&Arrival]) -> String {
    let of_row = |r: &&Arrival| format!("({}, unhex('{}'))", r.created_at, r.idp);
    let bodies = join(rows.iter().map(of_row));
    let mut kinds: BTreeMap<u16, BTreeSet<&str>> = BTreeMap::new();
    for r in rows {
        kinds.entry(r.kind).or_default().insert(&r.pk);
    }
    let of_kind = |(kind, authors): (&u16, &BTreeSet<&str>)| {
        let of = |pk: &&str| format!("startsWith(e.pubkey, unhex('{pk}'))");
        let authors: Vec<String> = authors.iter().map(of).collect();
        format!("(e.kind = {kind} AND ({}))", authors.join(" OR "))
    };
    let kinds: Vec<String> = kinds.iter().map(of_kind).collect();
    format!(
        "PREWHERE (e.created_at, substring(e.id, 1, 8)) IN ({bodies}) WHERE {}",
        kinds.join(" OR ")
    )
}

/// How many rows the next try has, after `e` ended the read of the bodies of the first `n`: a page that is over a limit of
/// the engine is over it at each try, so the first half of them. `None`: with no fewer, or after any other error.
fn fewer(rows: &[Arrival], n: usize, e: &ReadError) -> Option<usize> {
    let half = whole_groups(rows, (n / 2).max(1));
    (matches!(e, ReadError::QueryTooBroad { .. }) && half < n).then_some(half)
}

impl Reads<'_> {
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
        let mut c = Conditions::new(f, None);
        c.sql.push_str(&format!(" AND {}", one_of("epoch", epochs)));
        let sql = c.oldest(&Span { from, to }, after.rows, self.q.settings(IN_ORDER));
        let rows: Vec<Arrival> = self.fetch(&sql, f).await?;
        self.q.missed(&before).await?;
        if rows.is_empty() {
            return Ok((Vec::new(), Position::new(to.end())));
        }

        let room = self.room();
        let mut n = rows.len();
        // No estimate: it would plan the read a second time, which is most of its time. The engine refuses a statement
        // over the rows of the budget before it reads, and ends one over its time or the memory of its user.
        let mut bodies: Vec<Body> = loop {
            self.deadline = Instant::now() + self.budget.max_time;
            match self.fetch(&full(&rows[..n], room), f).await {
                Ok(bodies) => break bodies,
                Err(e) => n = fewer(&rows, n, &e).ok_or(e)?,
            }
        };
        // Its own time too: a page that the time ends here would be asked again without end.
        self.deadline = Instant::now() + self.budget.max_time;
        let read = u64::try_from(bodies.len()).unwrap_or(u64::MAX);
        if let Some(last) = bodies.last().filter(|last| last.found() > read) {
            let last = prefix(last.id());
            let last = rows.iter().position(|r| r.idp == last);
            n = last.map_or(n, |last| whole_groups(&rows, last + 1));
        }
        let at = if n == rows.len() && n < after.rows {
            // the last row, and no other one waits
            Position::new(to.end())
        } else {
            // The bodies of the rows that have no room are read for nothing, so the next page does not ask for many more.
            Position {
                key: rows[n - 1].at().end(),
                rows: (2 * n).min(ROWS),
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
    use crate::TooBroad;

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
