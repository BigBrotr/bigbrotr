//! A fill in slices, which is cut where it does not fit (docs/spec/statistics.md#slice-cut). A number of rows bounds no
//! memory: the tags of an event count too, and a stranger writes them.

use std::pin::Pin;

use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;

use super::place::{self, Target};
use super::{Job, Params, Session, Slice, count, open, rows, send, slices};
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
    pub tables: &'a [&'a str],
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

/// Puts the rows of `slice` in the target of `fill`, each once. A statement that finds too little memory is sent again for
/// each part of its slice, down to one event. After any other failure, and when one event does not fit, the target lacks
/// rows, and only a new run makes it whole.
pub async fn sliced(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<(), Error> {
    in_parts(
        job,
        session,
        fill.statement(),
        slice,
        Slice::bounds,
        |part| Box::pin(cut(job, fill, part)),
    )
    .await?;
    Ok(())
}

/// How many events a copy of the bodies takes at a time: the first number that fits
/// (docs/spec/statistics.md#tag-blocks, start values).
const EVENTS_AT_A_TIME: [u32; 3] = [512, 64, 8];

/// Puts the body rows of `slice` in the target of `fill`, as `sliced` does. The copy holds no key: a run of events with
/// long tags fills its memory, whatever the slice. So one that finds too little is sent again with fewer events at a
/// time, and only with the fewest for a part of the slice.
pub(in crate::stats) async fn copied(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<(), Error> {
    let bounds = |(events, part): (u32, Slice)| {
        let mut bounds = part.bounds();
        bounds.push(("block", events.into()));
        bounds
    };
    let smaller = |(events, part): (u32, Slice)| -> Cut<'_, (u32, Slice)> {
        Box::pin(async move {
            let fewer = EVENTS_AT_A_TIME.into_iter().find(|n| *n < events);
            if let Some(fewer) = fewer {
                return Ok(vec![(fewer, part)]);
            }
            let parts = cut(job, fill, part).await?;
            Ok(parts.into_iter().map(|part| (events, part)).collect())
        })
    };
    let whole = (EVENTS_AT_A_TIME[0], slice);
    in_parts(job, session, fill.statement(), whole, bounds, smaller).await?;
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

/// Puts the rows of the part `whole` in the target of `statement`, each once. `bounds` gives the parameters that name a
/// part. A part that finds too little memory goes in the parts that `cut` makes of it, in their order, which together hold
/// its rows once; when there are none, the failure of the part is that of the fill. Returns how many parts it took.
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
) -> Result<usize, Error> {
    let kind = statement.target.table();
    // The next part is the last one, so the parts of a part go in its place.
    let mut parts = vec![whole];
    let mut filled = 0;
    while let Some(part) = parts.pop() {
        session.prove().await?;
        place::slice(job.store, session, statement.target).await?;
        let params = [statement.params, &bounds(part)].concat();
        let query = BLOCKS.iter().fold(
            open(job.store, statement.sql, &params, kind)?,
            |query, (name, value)| query.with_setting(*name, *value),
        );
        if let Err(error) = send(job, session, query, kind).await {
            let smaller = if is_over_memory(&error) {
                cut(part).await?
            } else {
                Vec::new()
            };
            if smaller.is_empty() {
                return Err(error);
            }
            parts.extend(smaller.into_iter().rev());
            continue;
        }
        session.prove().await?;
        place::add_slice(job.store, session, statement.target).await?;
        filled += 1;
    }
    Ok(filled)
}

/// The parts of `slice`, in order, which hold each counted row of it once: the range packed again with half of its rows
/// as K, or the ids of one second in two. A range whose events share one second gives that second, with all of them.
/// None: one event cannot be cut.
async fn cut(job: Job<'_>, fill: Sliced<'_>, slice: Slice) -> Result<Vec<Slice>, Error> {
    if slice.a < slice.b {
        let of = async |k| count(job, fill.tables, fill.days, slice.a..=slice.b, k).await;
        let half = of(u64::MAX).await?.hours.values().sum::<u64>() / 2;
        let mut parts = slices(&of(half).await?, half);
        for part in &mut parts {
            // A cell at an end of the slice can begin before it or end after it.
            part.a = part.a.max(slice.a);
            part.b = part.b.min(slice.b);
        }
        return Ok(parts);
    }
    const FILE: &str = "id_ends";
    let mut found = Vec::new();
    for &table in fill.tables {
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
        between(self.p, self.q).map_or_else(Vec::new, |(q, p)| {
            vec![Keys { q, ..self }, Keys { p, ..self }]
        })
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
    use super::{Keys, between};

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
