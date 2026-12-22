//! The slices of a fill (docs/spec/statistics.md#slices): ranges of the key of its rows with at most K rows each, so the
//! keys of one statement fit the memory of the jobs whatever a day or a month holds.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;

use super::{Job, rows};
use crate::Error;
use crate::stats::sql;

/// The widths of the cells that a count gives, in values of the key: an hour, a minute and a second of `created_at`.
const WIDTHS: [u64; 3] = [3600, 60, 1];

const LOWEST: [u8; 32] = [0; 32];
const HIGHEST: [u8; 32] = [0xff; 32];

/// The rows that a fill reads, by the key that cuts them.
#[derive(Clone, Copy, Debug)]
pub enum Rows<'a> {
    /// The rows of these record tables with an insert day from the first to the second one, by `created_at`, and those
    /// of one second by `id`. Each read of the fill names `created_at BETWEEN {a} AND {b} AND id BETWEEN {i} AND {j}`.
    Record {
        tables: &'a [&'a str],
        days: (u16, u16),
    },
    /// The closed `req` and `neg` sessions that ended up to this insert day, by canonical relay. The fill names the
    /// relays `{r1}` to `{r2}`; those of one relay are never apart.
    Sessions { last: u16 },
}

/// The rows of a fill per cell of its key, each cell by its first value: every hour with a row, the minutes of each hour
/// above K, the seconds of each minute above K. The rows of two tables that one fill reads add up in a cell. Relays have
/// cells of the same widths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub hours: BTreeMap<u64, u64>,
    pub minutes: BTreeMap<u64, u64>,
    pub seconds: BTreeMap<u64, u64>,
}

/// One slice: the rows with a key of `a` to `b`, and in a part of one second only those with an id of `i` to `j`. All
/// four ends are in it: a relay can send `created_at` = 2^64 − 1 (docs/spec/data.md#conventions), which no `UInt64` is
/// above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slice {
    pub a: u64,
    pub b: u64,
    pub i: [u8; 32],
    pub j: [u8; 32],
}

/// The one row of `middle_id.sql`.
#[derive(Row, Deserialize)]
struct Ids {
    lowest: Option<[u8; 32]>,
    middle: Option<[u8; 32]>,
}

/// What a slice that did not fit is cut into.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Halves {
    /// Parts that hold each row of the slice once, in order, each with fewer keys than the slice.
    Parts(Vec<Slice>),
    /// The slice holds one event or one relay, named here, and nothing cuts it.
    One(String),
}

impl Slice {
    /// Every row with a key of `a` to `b`.
    pub fn new(a: u64, b: u64) -> Slice {
        Slice {
            a,
            b,
            i: LOWEST,
            j: HIGHEST,
        }
    }
}

impl Rows<'_> {
    /// The parameters that keep a statement of the fill inside `slice`.
    pub(super) fn params(self, slice: Slice) -> Vec<(&'static str, Value)> {
        match self {
            Rows::Record { .. } => vec![
                ("a", slice.a.into()),
                ("b", slice.b.into()),
                ("i", hex::encode(slice.i).into()),
                ("j", hex::encode(slice.j).into()),
            ],
            Rows::Sessions { .. } => vec![("r1", slice.a.into()), ("r2", slice.b.into())],
        }
    }

    /// The rows with a key in `range`, per cell of `width` values of it.
    async fn cells(
        self,
        job: Job<'_>,
        width: u64,
        range: &RangeInclusive<u64>,
    ) -> Result<Vec<(u64, u64)>, Error> {
        let (&a, &b) = (range.start(), range.end());
        match self {
            Rows::Record {
                tables,
                days: (d1, d2),
            } => {
                const FILE: &str = "count_rows";
                let mut cells = Vec::new();
                for &tbl in tables {
                    let params = [
                        ("tbl", tbl.into()),
                        ("width", width.into()),
                        ("d1", d1.into()),
                        ("d2", d2.into()),
                        ("a", a.into()),
                        ("b", b.into()),
                    ];
                    cells.extend(rows::<(u64, u64)>(job, sql::load(FILE)?, &params, FILE).await?);
                }
                Ok(cells)
            }
            Rows::Sessions { last } => {
                const FILE: &str = "count_sessions";
                let params = [
                    ("width", width.into()),
                    ("d2", last.into()),
                    ("r1", a.into()),
                    ("r2", b.into()),
                ];
                rows(job, sql::load(FILE)?, &params, FILE).await
            }
        }
    }

    /// Cuts `slice`: the range packed again with half of its rows as K, and one second at the middle one of its ids
    /// (docs/spec/statistics.md#slice-cut).
    pub(super) async fn halves(self, job: Job<'_>, slice: Slice) -> Result<Halves, Error> {
        let mut one = slice;
        if slice.a < slice.b {
            let range = slice.a..=slice.b;
            let whole = count(job, self, range.clone(), u64::MAX).await?;
            let half = whole.hours.values().sum::<u64>() / 2;
            let mut parts = slices(&count(job, self, range, half).await?, half);
            for part in &mut parts {
                // A cell at an end of the slice can begin before it or end after it.
                part.a = part.a.max(slice.a);
                part.b = part.b.min(slice.b);
            }
            match parts[..] {
                [part] if part.a == part.b => one = part,
                _ => return Ok(Halves::Parts(parts)),
            }
        }
        let Rows::Record { days: (d1, d2), .. } = self else {
            return Ok(Halves::One(format!("the relay {}", one.a)));
        };
        const FILE: &str = "middle_id";
        let mut params = self.params(one);
        params.retain(|(name, _)| *name != "b");
        params.extend([("d1", d1.into()), ("d2", d2.into())]);
        let ids: Vec<Ids> = rows(job, sql::load(FILE)?, &params, FILE).await?;
        Ok(match ids[..] {
            [
                Ids {
                    middle: Some(middle),
                    ..
                },
            ] => Halves::Parts(vec![
                Slice {
                    j: before(middle),
                    ..one
                },
                Slice { i: middle, ..one },
            ]),
            [
                Ids {
                    lowest: Some(lowest),
                    ..
                },
            ] => Halves::One(format!(
                "the event {} of created_at {}",
                hex::encode(lowest),
                one.a
            )),
            // A removal took the rows meanwhile.
            _ => Halves::Parts(Vec::new()),
        })
    }
}

/// The id before `id`, which is not the lowest one.
fn before(mut id: [u8; 32]) -> [u8; 32] {
    for byte in id.iter_mut().rev() {
        let borrows = *byte == 0;
        *byte = byte.wrapping_sub(1);
        if !borrows {
            break;
        }
    }
    id
}

/// Packs the counted cells into slices of at most `k` rows, the lowest key first: whole hours; an hour above `k` by its
/// minutes, a minute above `k` by its seconds; a second above `k` is one slice. The slices do not overlap and hold
/// every counted row. A cell above `k` whose parts `counts` lacks stays whole: no row is lost, and the slice is wide.
pub fn slices(counts: &Counts, k: u64) -> Vec<Slice> {
    let mut packed: Vec<(Slice, u64)> = Vec::new();
    let levels = [&counts.hours, &counts.minutes, &counts.seconds];
    cells(
        &levels,
        0..=u64::MAX,
        k,
        &mut |cell, n| match packed.last_mut() {
            Some((slice, sum)) if sum.saturating_add(n) <= k => {
                slice.b = cell.b;
                *sum += n;
            }
            _ => packed.push((cell, n)),
        },
    );
    packed.into_iter().map(|(slice, _)| slice).collect()
}

/// Gives each cell of `levels[0]` that begins in `range` to `each`, in order, and in the place of a cell above `k` the
/// cells of the next level inside it.
fn cells(
    levels: &[&BTreeMap<u64, u64>],
    range: RangeInclusive<u64>,
    k: u64,
    each: &mut impl FnMut(Slice, u64),
) {
    let Some((level, finer)) = levels.split_first() else {
        return;
    };
    let width = WIDTHS[WIDTHS.len() - levels.len()];
    for (&a, &n) in level.range(range) {
        let b = a.saturating_add(width - 1);
        match finer.first() {
            Some(parts) if n > k && parts.range(a..=b).next().is_some() => {
                cells(finer, a..=b, k, each);
            }
            _ => each(Slice::new(a, b), n),
        }
    }
}

/// Counts the rows of a fill with a key in `range` for `slices`. One statement per table and range counts the hours,
/// then each hour above `k` by minute and each minute above `k` by second.
pub async fn count(
    job: Job<'_>,
    of: Rows<'_>,
    range: RangeInclusive<u64>,
    k: u64,
) -> Result<Counts, Error> {
    let mut counts = Counts::default();
    let mut ranges = vec![range.clone()];
    for (width, level) in
        WIDTHS
            .into_iter()
            .zip([&mut counts.hours, &mut counts.minutes, &mut counts.seconds])
    {
        for part in &ranges {
            for (cell, n) in of.cells(job, width, part).await? {
                *level.entry(cell).or_default() += n;
            }
        }
        // Never past `range`: it can begin or end inside a cell.
        ranges = level
            .iter()
            .filter(|&(_, &n)| n > k)
            .map(|(&a, _)| a.max(*range.start())..=a.saturating_add(width - 1).min(*range.end()))
            .collect();
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::before;

    // Property: the id before one is the next lower number of 32 bytes, over every byte that borrows, so no id is
    // between the two parts of a second. Source of truth: the pairs written here.
    #[test]
    fn before_borrows_over_zero_bytes() {
        let id = |head: [u8; 3], rest: u8, last: u8| {
            let mut id = [rest; 32];
            id[..3].copy_from_slice(&head);
            id[31] = last;
            id
        };
        assert_eq!(before(id([7, 8, 9], 5, 4)), id([7, 8, 9], 5, 3));
        assert_eq!(before(id([7, 8, 9], 0, 0)), id([7, 8, 8], 255, 255));
        assert_eq!(before(id([7, 0, 0], 0, 0)), id([6, 255, 255], 255, 255));
        assert_eq!(before([255; 32]), id([255; 3], 255, 254));
    }
}
