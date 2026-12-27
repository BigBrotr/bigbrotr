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
    ("aggregation_in_order_max_block_bytes", "8000000"),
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
    let bounds = |part: Slice| {
        vec![
            ("a", part.a.into()),
            ("b", part.b.into()),
            ("i", hex::encode(part.i).into()),
            ("j", hex::encode(part.j).into()),
        ]
    };
    let statement = Statement {
        target: fill.target,
        sql: fill.sql,
        params: fill.params,
    };
    in_parts(job, session, statement, slice, bounds, |part| {
        Box::pin(cut(job, fill, part))
    })
    .await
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
/// its rows once; when there are none, the failure of the part is that of the fill.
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
) -> Result<(), Error> {
    let kind = statement.target.table();
    // The next part is the last one, so the parts of a part go in its place.
    let mut parts = vec![whole];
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

/// Whether the engine refused the statement its memory: `MEMORY_LIMIT_EXCEEDED`, or `CANNOT_WRITE_AFTER_BUFFER_CANCELED`,
/// with which the same refusal answers when another thread of the statement was writing at that moment
/// (docs/spec/statistics.md#slice-cut). The text of the engine can quote the bytes of an id, and of a text that is not
/// UTF-8 the client keeps the code alone, with no full stop after it.
pub(in crate::stats) fn is_over_memory(error: &Error) -> bool {
    matches!(
        error,
        Error::Store(bigbrotr_store::Error::ClickHouse {
            source: clickhouse::error::Error::BadResponse(text),
            ..
        }) if matches!(text.split('.').next(), Some("Code: 241" | "Code: 734"))
    )
}

#[cfg(test)]
mod tests {
    use clickhouse::error::Error as Engine;

    use super::{between, is_over_memory};
    use crate::Error;

    // Property: a refusal of memory is known by its two codes, with the text of the engine and without it, and no other
    // code is one. Source of truth: the forms that the client gave for one statement on ClickHouse 26.8.73.10, and the
    // two texts of code 734 that a fill at a memory limit gave there.
    #[test]
    fn over_memory_by_its_code() {
        let refused = |text: &str| {
            is_over_memory(&Error::Store(bigbrotr_store::Error::ClickHouse {
                at: "a test".to_owned(),
                source: Engine::BadResponse(text.to_owned()),
            }))
        };
        assert!(refused(
            "Code: 241. DB::Exception: Query memory limit exceeded: would use 38.15 MiB"
        ));
        assert!(refused("Code: 241"));
        for place in ["JoiningTransform", "FillingRightJoinSide"] {
            assert!(refused(&format!(
                "Code: 734. DB::Exception: Cannot write to canceled buffer: While executing {place}. \
                 (CANNOT_WRITE_AFTER_BUFFER_CANCELED)"
            )));
        }
        for other in [
            "Code: 24",
            "Code: 2410",
            "Code: 73",
            "Code: 243. DB::Exception: Cannot reserve 1.00 MiB, not enough space",
            "Code: 60. DB::Exception: Code: 241.",
            "Code: 60. DB::Exception: Code: 734.",
            "",
        ] {
            assert!(!refused(other), "{other}");
        }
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
