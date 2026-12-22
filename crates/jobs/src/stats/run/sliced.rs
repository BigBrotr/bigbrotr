//! A fill in slices, which is cut where it does not fit (docs/spec/statistics.md#slice-cut). A number of rows bounds no
//! memory: the tags of an event count too, and a stranger writes them.

use clickhouse::Row;
use serde::Deserialize;

use super::place::{self, Target};
use super::{Job, Params, Session, Slice, count, open, rows, send, slices};
use crate::Error;
use crate::stats::sql;

/// The bounds of the blocks that a statement of a slice holds: with those of the engine the blocks, not the keys, fill
/// the memory of a small machine (docs/spec/statistics.md#slice-cut, start values).
const BLOCKS: [(&str, &str); 3] = [
    ("min_insert_block_size_rows", "262144"),
    ("min_insert_block_size_bytes", "33554432"),
    ("aggregation_in_order_max_block_bytes", "8000000"),
];

/// One fill of `target`, sent slice by slice.
#[derive(Clone, Copy, Debug)]
pub struct Sliced<'a> {
    pub target: Target<'a>,
    /// The `INSERT INTO <table>_slice … SELECT` of one slice: each read of the record in it names
    /// `created_at BETWEEN {a} AND {b} AND id BETWEEN unhex({i}) AND unhex({j})`.
    pub sql: &'a str,
    /// The other parameters.
    pub params: Params<'a>,
    /// The record tables and the insert days whose rows the slices count.
    pub tables: &'a [&'a str],
    pub days: (u16, u16),
}

/// The row of `id_ends.sql`.
#[derive(Row, Deserialize)]
struct Ends {
    least: [u8; 32],
    most: [u8; 32],
}

/// Puts the rows of `slice` in the target of `fill`, each once. A statement that finds too little memory is sent again for
/// each part of its slice, down to one event. After any other failure, and when one event does not fit, the target lacks
/// rows, and only a new run makes it whole.
///
/// The proof of the lock before `<table>_slice` is made new keeps a run that lost its lock from emptying the one that
/// the run with the lock fills now; the one before the attach keeps its rows out of the tables of that run.
pub async fn sliced(
    job: Job<'_>,
    session: &Session,
    fill: Sliced<'_>,
    slice: Slice,
) -> Result<(), Error> {
    let kind = fill.target.table();
    // The next part is the last one, so the parts of a part go in its place.
    let mut parts = vec![slice];
    while let Some(part) = parts.pop() {
        session.prove().await?;
        place::slice(job.store, fill.target).await?;
        let params = [
            fill.params,
            &[
                ("a", part.a.into()),
                ("b", part.b.into()),
                ("i", hex::encode(part.i).into()),
                ("j", hex::encode(part.j).into()),
            ],
        ]
        .concat();
        let query = BLOCKS.iter().fold(
            open(job.store, fill.sql, &params, kind)?,
            |query, (name, value)| query.with_setting(*name, *value),
        );
        if let Err(error) = send(job, session, query, kind).await {
            let smaller = if over_memory(&error) {
                cut(job, fill, part).await?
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
        place::add_slice(job.store, fill.target).await?;
    }
    Ok(())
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
    let params = [
        ("a", slice.a.into()),
        ("i", hex::encode(slice.i).into()),
        ("j", hex::encode(slice.j).into()),
        ("d1", fill.days.0.into()),
        ("d2", fill.days.1.into()),
    ];
    let ends: Vec<Ends> = rows(job, sql::load(FILE)?, &params, FILE).await?;
    let between = ends
        .first()
        .and_then(|&Ends { least, most }| between(least, most));
    Ok(between.map_or_else(Vec::new, |(j, i)| {
        vec![Slice { j, ..slice }, Slice { i, ..slice }]
    }))
}

/// Two ids next to each other about halfway between `least` and `most`: the first is not below `least`, the second not
/// above `most`, so there is an event on both sides. None when the two are equal.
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

/// Whether the engine refused the statement its memory: `MEMORY_LIMIT_EXCEEDED`.
fn over_memory(error: &Error) -> bool {
    matches!(
        error,
        Error::Store(bigbrotr_store::Error::ClickHouse {
            source: clickhouse::error::Error::BadResponse(text),
            ..
        }) if text.starts_with("Code: 241.")
    )
}

#[cfg(test)]
mod tests {
    use super::between;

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
