//! The slices of a fill (docs/spec/statistics.md#slices): ranges of `created_at` with at most K rows each, so the keys
//! of one statement fit the memory of the jobs whatever a day or a month holds.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use bigbrotr_core::time::Partition;
use serde_json::Value;

use super::{Job, rows};
use crate::Error;
use crate::stats::sql;

/// The widths of the cells that a count gives, in seconds: an hour, a minute, a second.
const WIDTHS: [u64; 3] = [3600, 60, 1];

/// The rows of a fill per cell of `created_at`, each cell by its first second: every hour with a row, the minutes of
/// each hour above K, the seconds of each minute above K. The time before 2020 is one cell and never cut here, and so is
/// the time from 2040 on: a relay sends any `created_at`, and without them there are 175,320 hours at most. The rows of
/// two tables that one fill reads add up in a cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub hours: BTreeMap<u64, u64>,
    pub minutes: BTreeMap<u64, u64>,
    pub seconds: BTreeMap<u64, u64>,
}

/// The counted rows with a `created_at` of `a` to `b`, both in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub a: u64,
    pub b: u64,
    pub n: u64,
}

impl Counts {
    /// The cells, the oldest first: every hour; in the place of an hour above `k` its minutes, and in that of a minute
    /// above `k` its seconds.
    pub fn cells(&self, k: u64) -> Vec<Cell> {
        let mut found = Vec::new();
        cells(
            &[&self.hours, &self.minutes, &self.seconds],
            0..=u64::MAX,
            k,
            &mut found,
        );
        found
    }
}

/// One slice: the rows with `created_at BETWEEN a AND b` and `id BETWEEN i AND j`: every id, but in a part of one second
/// (docs/spec/statistics.md#slice-cut). All four ends are in it: a relay can send `created_at` = 2^64 − 1
/// (docs/spec/data.md#conventions), which no `UInt64` is above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slice {
    pub a: u64,
    pub b: u64,
    pub i: [u8; 32],
    pub j: [u8; 32],
}

impl Slice {
    /// Every event with a `created_at` of `a` to `b`.
    pub fn new(a: u64, b: u64) -> Slice {
        Slice {
            a,
            b,
            i: [0; 32],
            j: [0xff; 32],
        }
    }

    /// The parameters that name the slice in a statement.
    pub(super) fn bounds(self) -> Vec<(&'static str, Value)> {
        vec![
            ("a", self.a.into()),
            ("b", self.b.into()),
            ("i", hex::encode(self.i).into()),
            ("j", hex::encode(self.j).into()),
        ]
    }
}

/// The slices of at most `k` rows that hold every row of `cells`, the oldest first, as `next_slice` gives them.
pub fn slices(cells: &[Cell], k: u64) -> Vec<Slice> {
    let mut left = cells.iter().copied().rev().collect();
    std::iter::from_fn(|| next_slice(&mut left, k))
        .map(|(slice, _)| slice)
        .collect()
}

/// Takes the next slice of at most `rows` rows from `left`, whose last cell is the oldest, and says how many rows it has.
/// It is whole cells. A cell above `rows` gives as many of its seconds as would hold them if its rows lay evenly in its
/// time; one second is never cut, so a slice above `rows` is one second, or a part of a cell with more rows than its time
/// says.
pub(super) fn next_slice(left: &mut Vec<Cell>, rows: u64) -> Option<(Slice, u64)> {
    let mut cell = left.pop()?;
    if cell.n > rows && cell.a < cell.b {
        let seconds = u128::from(cell.b - cell.a) + 1;
        let share = |of: u64, whole: u128, by: u128| {
            u64::try_from(u128::from(of) * by / whole).unwrap_or(u64::MAX)
        };
        // Fewer than all of them, because `rows` is below `cell.n`.
        let part = share(rows, u128::from(cell.n), seconds).max(1);
        let n = share(cell.n, seconds, u128::from(part));
        let b = cell.a + (part - 1);
        left.push(Cell {
            a: b + 1,
            b: cell.b,
            n: cell.n - n,
        });
        return Some((Slice::new(cell.a, b), n));
    }
    while let Some(next) = left.pop_if(|next| cell.n.saturating_add(next.n) <= rows) {
        cell = Cell {
            a: cell.a,
            b: next.b,
            n: cell.n + next.n,
        };
    }
    Some((Slice::new(cell.a, cell.b), cell.n))
}

/// Puts each cell of `levels[0]` that begins in `range` in `found`, in order, and in the place of a cell above `k` the
/// cells of the next level inside it.
fn cells(
    levels: &[&BTreeMap<u64, u64>],
    range: RangeInclusive<u64>,
    k: u64,
    found: &mut Vec<Cell>,
) {
    let Some((level, finer)) = levels.split_first() else {
        return;
    };
    let width = WIDTHS[WIDTHS.len() - levels.len()];
    for (&a, &n) in level.range(range) {
        let b = last(a, width);
        match finer.first() {
            Some(parts) if n > k && parts.range(a..=b).next().is_some() => {
                cells(finer, a..=b, k, found);
            }
            _ => found.push(Cell { a, b, n }),
        }
    }
}

/// The last second of the cell of `width` seconds that begins at `a`.
pub(super) fn last(a: u64, width: u64) -> u64 {
    match Partition::of(a) {
        all @ (Partition::BEFORE_2020 | Partition::FROM_2040) => *all.seconds().end(),
        _ => a + (width - 1),
    }
}

/// A table that a fill reads, and for how many rows of K one of its rows counts (docs/spec/statistics.md#slices).
pub type Counted<'a> = (&'a str, u64);

/// Counts the rows of a fill for its slices: the rows of the tables `tables` that the fill reads, with an insert day of
/// `d1` to `d2` and `created_at` in `range`. One statement per table and range counts the hours, then each hour above `k`
/// by minute and each minute above `k` by second.
pub async fn count(
    job: Job<'_>,
    tables: &[Counted<'_>],
    (d1, d2): (u16, u16),
    range: RangeInclusive<u64>,
    k: u64,
) -> Result<Counts, Error> {
    const FILE: &str = "count_rows";
    let sql = sql::load(FILE)?;
    let mut counts = Counts::default();
    let mut ranges = vec![range.clone()];
    for (width, level) in
        WIDTHS
            .into_iter()
            .zip([&mut counts.hours, &mut counts.minutes, &mut counts.seconds])
    {
        for part in &ranges {
            for &(tbl, times) in tables {
                let params = [
                    ("tbl", tbl.into()),
                    ("width", width.into()),
                    ("d1", d1.into()),
                    ("d2", d2.into()),
                    ("a", (*part.start()).into()),
                    ("b", (*part.end()).into()),
                ];
                for (cell, n) in rows::<(u64, u64)>(job, sql, &params, FILE).await? {
                    let rows = level.entry(cell).or_default();
                    *rows = rows.saturating_add(n.saturating_mul(times));
                }
            }
        }
        ranges = level
            .iter()
            .filter(|&(&a, &n)| n > k && last(a, width) - a < width)
            // `range` can begin or end inside a cell.
            .map(|(&a, _)| a.max(*range.start())..=last(a, width).min(*range.end()))
            .collect();
    }
    Ok(counts)
}
