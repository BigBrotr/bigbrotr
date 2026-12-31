//! A fill in slices, which is cut where it does not fit (docs/spec/statistics.md#slice-cut). A number of rows bounds no
//! memory: the tags of an event count too, and a stranger writes them.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::pin::Pin;
use std::time::Duration;

use bigbrotr_core::time::Partition;
use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;

use super::place::{self, Target};
use super::slices::{last, next_slice};
use super::{Cell, Counted, Job, Params, Session, Slice, count, open, rows, send};
use crate::Error;
use crate::stats::sql;

/// The bounds of the blocks that a statement of a slice holds: with those of the engine the blocks, not the keys, fill
/// the memory of a small machine (docs/spec/statistics.md#slice-cut, start values).
const BLOCKS: [(&str, &str); 3] = [
    ("min_insert_block_size_rows", "262144"),
    ("min_insert_block_size_bytes", "33554432"),
    ("aggregation_in_order_max_block_bytes", "1000000"),
];

/// One fill of `target`, sent slice by slice.
#[derive(Clone, Copy, Debug)]
pub struct Sliced<'a> {
    pub target: Target,
    /// The `INSERT INTO <table>_slice … SELECT` of one slice: each read of the record in it names
    /// `created_at BETWEEN {a} AND {b} AND id BETWEEN unhex({i}) AND unhex({j})`.
    pub sql: &'a str,
    /// The other parameters.
    pub params: Params<'a>,
    /// The tables, with `created_at`, `id` and `ins`, and the insert days whose rows the slices count.
    pub tables: &'a [Counted<'a>],
    pub days: (u16, u16),
}

impl<'a> Sliced<'a> {
    fn statement(self) -> Statement<'a> {
        Statement {
            target: self.target,
            sql: self.sql,
            params: self.params,
        }
    }
}

/// The lowest and the highest of the keys of a part: the row of `id_ends.sql` and of `author_ends.sql`.
#[derive(Row, Deserialize)]
struct Ends {
    least: [u8; 32],
    most: [u8; 32],
}

/// Where the rows of a range of `created_at` lie: the row of `middle_second.sql`.
#[derive(Row, Deserialize)]
struct Middle {
    first: u64,
    middle: u64,
    last: u64,
    n: u64,
}

/// Puts the rows of `slice` in the target of `fill`, each once. A statement that finds too little memory is sent again for
/// each part of its slice, down to one event. After any other failure, and when one event does not fit, the target lacks
/// rows, and only a new run makes it whole.
pub async fn sliced(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<(), Error> {
    cut_to_fit(job, session, fill, slice).await?;
    Ok(())
}

/// `sliced`; returns how it went, as `in_parts`.
async fn cut_to_fit(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<Went, Error> {
    in_parts(
        job,
        session,
        fill.statement(),
        slice,
        Slice::bounds,
        |part| Box::pin(cut(job, fill, part)),
    )
    .await
}

/// The memory brings a slice to this part of its rows at most (start value).
const SMALLEST: u64 = 64;

/// How long a statement takes at most, about (docs/spec/statistics.md#slice-time): the live writes wait for its end alone
/// (start value).
const WANTED: Duration = Duration::from_secs(15);

/// How many rows the next statement of a fill takes (docs/spec/statistics.md#slice-time). The memory gives the most: a
/// statement that finds too little has read most of its rows before it fails, so after one the size of the largest part
/// that fitted is the most. Time gives the rest: the next one takes as many rows as the last one says that it does in
/// `WANTED`.
#[derive(Clone, Copy, Debug)]
struct Size {
    rows: u64,
    most: u64,
    /// What the memory and what the time bring it to at most.
    least: (u64, u64),
    /// The rows and the milliseconds of the last statement that was not cut.
    last: Option<(u64, u64)>,
    /// The milliseconds that a statement takes whatever its rows, for the files that it opens: the line through the last
    /// two of different sizes gives it.
    fixed: u64,
}

impl Size {
    /// For slices of at most `most` rows, the first of at most `first`.
    fn new(most: u64, first: u64) -> Size {
        let rows = first.min(most);
        Size {
            rows,
            most,
            least: ((most / SMALLEST).max(1), (rows / 2).max(1)),
            last: None,
            fixed: 0,
        }
    }

    /// Learns from a slice of `n` rows that began with this size and went as `went`. A slice that is a part of an hour can
    /// have more rows than its size, and then so has the part of it that fitted.
    fn after(&mut self, n: u64, went: Went) {
        if went.cuts > 0 {
            let fitted = self.rows.max(n).checked_shr(went.cuts).unwrap_or(0);
            self.most = fitted.max(self.least.0).min(self.most);
            self.rows = self.rows.min(self.most);
            return;
        }
        let (n, ms) = (n.max(1), millis(went.took).max(1));
        if let Some((m, before)) = self.last.replace((n, ms)) {
            let (small, large) = ((m, before).min((n, ms)), (m, before).max((n, ms)));
            // Two about as large say nothing of it.
            if large.0 / 2 >= small.0 {
                let of = |rows: u64, ms: u64| u128::from(rows) * u128::from(ms);
                let fixed = of(large.0, small.1).saturating_sub(of(small.0, large.1));
                self.fixed = whole(fixed / u128::from(large.0 - small.0));
            }
        }
        // Where that is most of the time, a smaller statement ends no sooner and there are more of them: so it takes twice
        // as long, and half of the time goes to its rows.
        let fixed = self.fixed.min(ms - 1);
        let wanted = millis(WANTED).max(fixed.saturating_mul(2)) - fixed;
        let rows = u128::from(n) * u128::from(wanted) / u128::from(ms - fixed);
        let rows = whole(rows).min(self.rows.saturating_mul(2));
        self.rows = rows.max(self.least.1).min(self.most);
    }
}

fn millis(time: Duration) -> u64 {
    whole(time.as_millis())
}

fn whole(n: u128) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Puts the rows of `cells` in the target of `fill`, each once, in slices of at most `most` rows, the first of at most
/// `first`; the size of each one follows from the one before it (`Size`). The largest part of a slice that was cut counts,
/// because a stranger can make one second as heavy as he likes, and what that second needs says nothing of the slices after
/// it.
pub async fn each_sliced(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    cells: &[Cell],
    (most, first): (u64, u64),
) -> Result<(), Error> {
    let mut size = Size::new(most, first);
    let mut left = cells.iter().copied().rev().collect();
    while let Some((slice, mut n)) = next_slice(&mut left, size.rows) {
        let went = cut_to_fit(job, session, fill, slice).await?;
        if went.cuts > 0 {
            // `n` is what its time says, not what it has.
            let has = count(job, fill.tables, fill.days, slice.a..=slice.b, u64::MAX).await?;
            n = has.hours.values().sum();
        }
        size.after(n, went);
    }
    Ok(())
}

/// The blocks of a copy of the bodies: the events that it takes at a time, and the rows that it gathers for a part of the
/// table. The first pair that fits is used (docs/spec/statistics.md#tag-blocks, start values).
const BLOCKS_OF_A_COPY: [(u32, u32); 3] = [(512, 262_144), (64, 4_096), (8, 2_048)];

/// A piece of a copy has this part of the rows of a slice, for one long statement gives the engine back to the live
/// writes at its end alone (docs/spec/statistics.md#one-copy, start value).
const PIECES_OF_A_SLICE: u64 = 8;
/// And this many rows at least: a statement has a cost of its own (start value).
const LEAST_PIECE: u64 = 10_000;

/// The events of one statement of a copy of the bodies: whole months, or a part of the authors of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::stats) struct Piece {
    slice: Slice,
    authors: Keys,
}

/// The pieces of a copy of the bodies of `days` in `events` with a `created_at` in `range`, for slices of `k` rows. The
/// table `events` has a partition for a month, and its key begins with the kind and the author: so each piece reads the
/// files of its own rows alone, and a cut by the hour or the id would read a month once for each part.
pub(in crate::stats) async fn pieces(
    job: Job<'_>,
    events: &str,
    days: (u16, u16),
    range: RangeInclusive<u64>,
    k: u64,
) -> Result<Vec<Piece>, Error> {
    let counts = count(job, &[(events, 1)], days, range.clone(), u64::MAX).await?;
    let mut pieces = packed(&counts.hours, (k / PIECES_OF_A_SLICE).max(LEAST_PIECE));
    for Piece { slice, .. } in &mut pieces {
        slice.a = slice.a.max(*range.start());
        slice.b = slice.b.min(*range.end());
    }
    Ok(pieces)
}

/// The months of `hours`, the oldest first, as pieces of at most `rows` rows. A month with more is as many pieces as it
/// has times this number, each an equal range of the authors.
fn packed(hours: &BTreeMap<u64, u64>, rows: u64) -> Vec<Piece> {
    let mut months: Vec<(Partition, Slice, u64)> = Vec::new();
    for (&hour, &n) in hours {
        let end = last(hour, 3_600);
        let month = Partition::of(hour);
        match months.last_mut() {
            Some((last, slice, sum)) if *last == month || *sum + n <= rows => {
                (*last, slice.b) = (month, end);
                *sum += n;
            }
            _ => months.push((month, Slice::new(hour, end), n)),
        }
    }
    let of_month = |(_, slice, n): (_, _, u64)| {
        let authors = Keys::even(n, rows).into_iter();
        authors.map(move |authors| Piece { slice, authors })
    };
    months.into_iter().flat_map(of_month).collect()
}

/// Puts the body rows of `pieces` in the target of `fill`, each once. The copy holds no key: a run of events with long
/// tags fills its memory, whatever the piece. So one that finds too little is sent again with smaller blocks, and only
/// with the smallest for a part of its slice.
pub(in crate::stats) async fn copied(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    pieces: &[Piece],
) -> Result<(), Error> {
    let bounds = |((events, gathered), piece): ((u32, u32), Piece)| {
        let mut bounds = piece.slice.bounds();
        bounds.extend(piece.authors.bounds());
        bounds.extend([("block", events.into()), ("gathered", gathered.into())]);
        bounds
    };
    let smaller = |(blocks, piece): ((u32, u32), Piece)| -> Cut<'_, ((u32, u32), Piece)> {
        Box::pin(async move {
            let fewer = BLOCKS_OF_A_COPY.into_iter().find(|b| b.0 < blocks.0);
            if let Some(fewer) = fewer {
                return Ok(vec![(fewer, piece)]);
            }
            let parts = cut(job, fill, piece.slice).await?.into_iter();
            Ok(parts
                .map(|slice| (blocks, Piece { slice, ..piece }))
                .collect())
        })
    };
    for &piece in pieces {
        let whole = (BLOCKS_OF_A_COPY[0], piece);
        in_parts(job, session, fill.statement(), whole, bounds, smaller).await?;
    }
    Ok(())
}

/// The statement of one part of a fill: an `INSERT INTO <table>_slice … SELECT`, with the parameters that every part has.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Statement<'a> {
    pub(crate) target: Target,
    pub(crate) sql: &'a str,
    pub(crate) params: Params<'a>,
}

/// The smaller parts of a part. The type names `Send`, for maintain runs each job in a task of its own.
pub(crate) type Cut<'a, P> = Pin<Box<dyn Future<Output = Result<Vec<P>, Error>> + Send + 'a>>;

/// How the parts of a part went (`in_parts`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Went {
    /// How often the part was cut that was cut the least: 0 when one statement held the whole.
    pub(crate) cuts: u32,
    /// How long the engine worked on the last statement.
    pub(crate) took: Duration,
}

/// Puts the rows of the part `whole` in the target of `statement`, each once. `bounds` gives the parameters that name a
/// part. A part that finds too little memory goes in the parts that `cut` makes of it, in their order, which together hold
/// its rows once; when there are none, the failure of the part is that of the fill. So is that of the smallest piece, which
/// is asked before the first cut.
///
/// The proof of the lock before `<table>_slice` is made empty keeps a run that lost its lock from emptying the one that
/// the run with the lock fills now; the one before the attach keeps its rows out of the tables of that run.
pub(crate) async fn in_parts<'a, P: Copy>(
    job: Job<'_>,
    session: &Session,
    statement: Statement<'_>,
    whole: P,
    bounds: impl Fn(P) -> Vec<(&'static str, Value)>,
    cut: impl Fn(P) -> Cut<'a, P>,
) -> Result<Went, Error> {
    // Each part with the number of its cuts. The next one is the last, so the parts of a part go in its place.
    let mut parts = vec![(whole, 0)];
    let mut went = Went {
        cuts: u32::MAX,
        took: Duration::ZERO,
    };
    while let Some((part, cuts)) = parts.pop() {
        match in_one(job, session, statement, &bounds(part)).await {
            Ok(took) => {
                went.took = took;
                went.cuts = went.cuts.min(cuts);
            }
            Err(error) => {
                let smaller = if is_over_memory(&error) {
                    cut(part).await?
                } else {
                    Vec::new()
                };
                let Some(&first) = smaller.first() else {
                    return Err(error);
                };
                if cuts == 0 {
                    smallest_fits(job, session, statement, first, &bounds, &cut).await?;
                }
                parts.extend(smaller.into_iter().rev().map(|part| (part, cuts + 1)));
            }
        }
    }
    Ok(went)
}

/// Fails when the smallest piece of `part` does not fit either: then what fills the memory is not what `cut` cuts, and no
/// cut helps. No number of a refused statement says that: its memory is the limit in any case, and where a few long rows
/// fill it, a half stops at the same row as the whole. The rows of the piece go nowhere: a part that follows has them.
async fn smallest_fits<'a, P: Copy>(
    job: Job<'_>,
    session: &Session,
    statement: Statement<'_>,
    mut part: P,
    bounds: &impl Fn(P) -> Vec<(&'static str, Value)>,
    cut: &impl Fn(P) -> Cut<'a, P>,
) -> Result<(), Error> {
    while let Some(&first) = cut(part).await?.first() {
        part = first;
    }
    let target = statement.target;
    let kind = format!("{}.smallest", target.table());
    into_slice(job, session, statement, &bounds(part), &kind).await?;
    place::leave_slice(session, target);
    Ok(())
}

/// Puts the rows of the one part that `bounds` names in the target of `statement`, by one statement, and gives how long the
/// engine worked on it. One that fails puts no row there.
pub(crate) async fn in_one(
    job: Job<'_>,
    session: &Session,
    statement: Statement<'_>,
    bounds: Params<'_>,
) -> Result<Duration, Error> {
    let target = statement.target;
    let took = into_slice(job, session, statement, bounds, target.table()).await?;
    session.prove().await?;
    place::add_slice(job.store, session, target).await?;
    Ok(took)
}

/// Makes `<table>_slice` empty and puts the rows of the one part that `bounds` names there.
async fn into_slice(
    job: Job<'_>,
    session: &Session,
    statement: Statement<'_>,
    bounds: Params<'_>,
    kind: &str,
) -> Result<Duration, Error> {
    session.prove().await?;
    place::slice(job.store, session, statement.target).await?;
    let params = [statement.params, bounds].concat();
    let query = BLOCKS.iter().fold(
        open(job.store, statement.sql, &params, kind)?,
        |query, (name, value)| query.with_setting(*name, *value),
    );
    send(job, session, query, kind).await
}

/// The parts of `slice`, in order, which hold each counted row of it once: the range in two at a second about in the middle
/// of its rows, or the ids of one second in two. A range whose events share one second gives that second, with all of them.
/// None: one event cannot be cut.
async fn cut(job: Job<'_>, fill: Sliced<'_>, slice: Slice) -> Result<Vec<Slice>, Error> {
    if slice.a < slice.b {
        const FILE: &str = "middle_second";
        let mut found: Vec<Middle> = Vec::new();
        for &(table, _) in fill.tables {
            let params = [
                ("tbl", table.into()),
                ("a", slice.a.into()),
                ("b", slice.b.into()),
                ("d1", fill.days.0.into()),
                ("d2", fill.days.1.into()),
            ];
            found.extend(rows::<Middle>(job, sql::load(FILE)?, &params, FILE).await?);
        }
        let first = found.iter().map(|m| m.first).min();
        let last = found.iter().map(|m| m.last).max();
        let middle = found.iter().max_by_key(|m| m.n).map(|m| m.middle);
        return Ok(match (first, middle, last) {
            (Some(a), Some(_), Some(b)) if a == b => vec![Slice::new(a, a)],
            // A second with most of the rows is the first one of its part, and then alone in it.
            (Some(a), Some(middle), Some(b)) => {
                let second = middle.max(a + 1);
                vec![Slice::new(a, second - 1), Slice::new(second, b)]
            }
            _ => Vec::new(),
        });
    }
    const FILE: &str = "id_ends";
    let mut found = Vec::new();
    for &(table, _) in fill.tables {
        let params = [
            ("tbl", table.into()),
            ("a", slice.a.into()),
            ("i", hex::encode(slice.i).into()),
            ("j", hex::encode(slice.j).into()),
            ("d1", fill.days.0.into()),
            ("d2", fill.days.1.into()),
        ];
        found.extend(rows::<Ends>(job, sql::load(FILE)?, &params, FILE).await?);
    }
    let least = found.iter().map(|ends| ends.least).min();
    let most = found.iter().map(|ends| ends.most).max();
    let halves = least
        .zip(most)
        .and_then(|(least, most)| between(least, most));
    Ok(halves.map_or_else(Vec::new, |(j, i)| {
        vec![Slice { j, ..slice }, Slice { i, ..slice }]
    }))
}

/// Where the keys that `file` finds are cut in two: the last key of the one part and the first of the other. `None`: they
/// are one key, or none.
pub(in crate::stats) async fn halves(
    job: Job<'_>,
    file: &'static str,
    params: Params<'_>,
) -> Result<Option<([u8; 32], [u8; 32])>, Error> {
    let ends: Vec<Ends> = rows(job, sql::load(file)?, params, file).await?;
    Ok(ends
        .first()
        .and_then(|&Ends { least, most }| between(least, most)))
}

/// A part of the keys, `p` to `q`, both in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keys {
    pub(crate) p: [u8; 32],
    pub(crate) q: [u8; 32],
}

impl Keys {
    pub(crate) const ALL: Keys = Keys {
        p: [0; 32],
        q: [0xff; 32],
    };

    /// Every key in parts of the same range, one for each `of` of `rows`: keys look random, so the parts hold about the
    /// same rows, and one that does not fit is cut (docs/spec/statistics.md#slice-cut).
    pub(crate) fn even(rows: u64, of: u64) -> Vec<Keys> {
        const FIRSTS: u64 = 1 << 16;
        let parts = rows.div_ceil(of.max(1)).clamp(1, FIRSTS);
        let first = |part: u64| {
            let mut key = [0; 32];
            // Below 2^16, for `part` is below `parts`.
            let head = u16::try_from(part * FIRSTS / parts).unwrap_or(u16::MAX);
            key[..2].copy_from_slice(&head.to_be_bytes());
            key
        };
        (0..parts)
            .map(|part| {
                let mut q = [0xff; 32];
                if part + 1 < parts {
                    // The head of the next part is above 0, so this one ends one below it.
                    let next = first(part + 1);
                    let head = u16::from_be_bytes([next[0], next[1]]) - 1;
                    q[..2].copy_from_slice(&head.to_be_bytes());
                }
                Keys { p: first(part), q }
            })
            .collect()
    }

    pub(crate) fn bounds(self) -> Vec<(&'static str, Value)> {
        vec![
            ("p", hex::encode(self.p).into()),
            ("q", hex::encode(self.q).into()),
        ]
    }

    /// The part in two halves of its range; none: it is one key.
    pub(crate) fn halves(self) -> Vec<Keys> {
        between(self.p, self.q).map_or_else(Vec::new, |at| self.cut(at).into())
    }

    /// The part in two, at what `halves` found: the last key of the one and the first of the other.
    pub(in crate::stats) fn cut(self, (q, p): ([u8; 32], [u8; 32])) -> [Keys; 2] {
        [Keys { q, ..self }, Keys { p, ..self }]
    }
}

/// Two keys next to each other about halfway between `least` and `most`: the first is not below `least`, the second not
/// above `most`, so there is a key on both sides. None when the two are equal.
fn between(least: [u8; 32], most: [u8; 32]) -> Option<([u8; 32], [u8; 32])> {
    let at = (0..32).find(|&n| least[n] != most[n])?;
    let half = least[at].midpoint(most[at]);
    let (mut low, mut high) = (least, most);
    low[at] = half;
    low[at + 1..].fill(0xff);
    high[at] = half + 1;
    high[at + 1..].fill(0);
    Some((low, high))
}

/// Whether the engine refused the statement its memory (docs/spec/statistics.md#slice-cut).
pub(in crate::stats) fn is_over_memory(error: &Error) -> bool {
    matches!(error, Error::Store(error) if error.is_over_memory())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use super::{Keys, Piece, Size, Went, between, packed};
    use crate::stats::run::Slice;

    // Property: after a slice that was cut the next one has at most the rows of its largest part, by the rows that the
    // slice had, and time makes none larger than that; never less than a 64th of the most rows, nor none. Source of truth:
    // the numbers written here.
    #[test]
    fn a_slice_begins_with_the_largest_part() {
        let cut = |cuts| Went {
            cuts,
            took: Duration::ZERO,
        };
        let mut size = Size::new(6_400, 6_400);
        assert_eq!(size.rows, 6_400);
        size.after(6_400, cut(0));
        assert_eq!(size.rows, 6_400);
        size.after(6_400, cut(1));
        assert_eq!(size.rows, 3_200);
        size.after(3_200, cut(0));
        assert_eq!(size.rows, 3_200);
        for cuts in [2, 63, 64, u32::MAX] {
            let mut size = size;
            size.after(3_200, cut(1));
            size.after(1_600, cut(cuts));
            assert_eq!(size.rows, (1_600_u64 >> cuts.min(4)).max(100), "{cuts}");
        }
        let mut size = Size::new(3, 1);
        size.after(1, cut(5));
        assert_eq!(size.rows, 1);

        // A part of an hour that has eight times its size: a quarter of it fits, so the size is not too large.
        let mut size = Size::new(6_400, 400);
        size.after(3_200, cut(2));
        assert_eq!((size.rows, size.most), (400, 800));
        size.after(400, cut(0));
        assert_eq!(size.rows, 800);
        // What fits only falls.
        size.after(6_400, cut(1));
        assert_eq!((size.rows, size.most), (800, 800));
        size.after(6_400, cut(4));
        assert_eq!((size.rows, size.most), (400, 400));
    }

    // Property: a fill begins small. A statement that ended soon is followed by one of twice its rows at most, up to the
    // most; one that took too long by so many rows as take 15 s, and never by less than half of the first; one that ends
    // as late with half of the rows, by a larger one. Source of truth: the times written here, of an engine that takes
    // `fixed` ms for a statement and `per` ms for each 1,000 of its rows.
    #[test]
    fn a_statement_takes_the_wanted_time() {
        let sizes = |fixed: u64, per: u64, n: usize| -> Vec<u64> {
            let mut size = Size::new(4_800_000, 500_000);
            let next = || {
                let rows = size.rows;
                let took = Duration::from_millis(fixed + per * rows / 1_000);
                size.after(rows, Went { cuts: 0, took });
                rows
            };
            std::iter::repeat_with(next).take(n).collect()
        };
        let doubled = [500_000, 1_000_000, 2_000_000, 4_000_000, 4_800_000];
        assert_eq!(sizes(300, 1, 6)[..5], doubled);
        // 12.5 s, then 15 s each.
        assert_eq!(sizes(0, 25, 4)[1..], [600_000; 3]);
        // 60 s for the first.
        assert_eq!(sizes(0, 120, 4), [500_000, 250_000, 250_000, 250_000]);
        // 30 s for the files: a half ends 1 s sooner, and the time of the rows may be as long as that of the files.
        assert_eq!(
            sizes(30_000, 2, 7)[1..],
            [250_000, 500_000, 1_000_000, 2_000_000, 4_000_000, 4_800_000]
        );
        // 5 s for them: 10 s are left for the rows.
        assert_eq!(
            sizes(5_000, 5, 5)[1..],
            [1_000_000, 2_000_000, 2_000_000, 2_000_000]
        );
    }

    // Property: the months of a copy go together up to the bound, a month above it goes in ranges of its authors that
    // follow each other and hold every key, and no piece has a part of a month beside another month. Source of truth: the
    // hours written here; 2024-01 begins at 1704067200, 2024-02 at 1706745600, 2024-03 at 1709251200.
    #[test]
    fn months_and_authors() {
        let (january, february, march) = (1_704_067_200, 1_706_745_600, 1_709_251_200);
        let last = 2_208_988_800;
        let hours = BTreeMap::from([
            (0, 30),
            (january, 40),
            (january + 7_200, 30),
            (february, 1),
            (march, 150),
            (march + 3_600, 101),
            (last, 100),
        ]);
        let whole = |a, b| Piece {
            slice: Slice::new(a, b),
            authors: Keys::ALL,
        };
        let pieces = packed(&hours, 100);
        assert_eq!(pieces[0], whole(0, january + 7_200 + 3_599));
        assert_eq!(pieces[1], whole(february, february + 3_599));
        assert_eq!(pieces[5], whole(last, u64::MAX));
        assert_eq!(pieces.len(), 6);
        let of_march = &pieces[2..5];
        let march = Slice::new(march, march + 7_199);
        assert!(of_march.iter().all(|piece| piece.slice == march));
        assert_eq!(of_march[0].authors.p, Keys::ALL.p);
        assert_eq!(of_march[2].authors.q, Keys::ALL.q);
        for pair in of_march.windows(2) {
            let (last, first) = (pair[0].authors.q, pair[1].authors.p);
            assert_eq!(between(last, first), Some((last, first)));
        }
    }

    // Property: the parts follow each other over every key, one for each so many rows, at most one for each pair of first
    // bytes; a part is cut in two halves without a gap down to one key. Source of truth: the ranges written here.
    #[test]
    fn parts_hold_every_key() {
        let keys = |p: u16, q: u16| {
            let mut keys = Keys {
                p: [0; 32],
                q: [0xff; 32],
            };
            keys.p[..2].copy_from_slice(&p.to_be_bytes());
            keys.q[..2].copy_from_slice(&q.to_be_bytes());
            keys
        };
        assert_eq!(Keys::even(0, 20), [keys(0, 0xffff)]);
        assert_eq!(Keys::even(20, 20), [keys(0, 0xffff)]);
        assert_eq!(Keys::even(21, 20), [keys(0, 0x7fff), keys(0x8000, 0xffff)]);
        let thirds = [keys(0, 0x5554), keys(0x5555, 0xaaa9), keys(0xaaaa, 0xffff)];
        assert_eq!(Keys::even(50, 20), thirds);
        let most = Keys::even(u64::MAX, 2);
        assert_eq!(most.len(), 65_536);
        assert_eq!(most.last(), Some(&keys(0xffff, 0xffff)));
        let halves = keys(0, 0xffff).halves();
        assert_eq!(halves, [keys(0, 0x7fff), keys(0x8000, 0xffff)]);
        let one = Keys {
            p: [7; 32],
            q: [7; 32],
        };
        assert_eq!(one.halves(), []);
    }

    // Property: no id lies between the two parts of a second, and the lowest and the highest id are in different parts,
    // so each cut makes both smaller; one id cannot be cut. Source of truth: the ids written here.
    #[test]
    fn between_two_ids() {
        let id = |head: [u8; 3], rest: u8| {
            let mut id = [rest; 32];
            id[..3].copy_from_slice(&head);
            id
        };
        assert_eq!(
            between([0; 32], [0xff; 32]),
            Some((id([127, 255, 255], 255), id([128, 0, 0], 0)))
        );
        assert_eq!(
            between(id([7, 8, 9], 200), id([7, 9, 0], 3)),
            Some((id([7, 8, 255], 255), id([7, 9, 0], 0)))
        );
        assert_eq!(
            between(id([7, 8, 9], 0), id([7, 8, 255], 0)),
            Some((id([7, 8, 132], 255), id([7, 8, 133], 0)))
        );
        let mut next = id([7, 8, 9], 5);
        next[31] = 6;
        assert_eq!(
            between(id([7, 8, 9], 5), next),
            Some((id([7, 8, 9], 5), next))
        );
        assert_eq!(between(next, next), None);
    }
}
