//! Rows of a ClickHouse table as files, and back. One file is one statement over a stretch of the key, in Parquet, which
//! any program can read; where to cut is asked from the index, which reads no row.

use super::list::{Draft, Rows};
use crate::{Error, Store, ch_error, count};

/// The bytes of a file (start value), by what its rows take on the disk of the engine: Parquet takes 1 to 1.1 times that
/// (measured). maintain has 64 MB and holds one file whole; the engine takes 150 MB to write one and 300 MB to load one,
/// which the smallest installation has.
const FILE: usize = 16 << 20;
/// No file has more, but one of a single step: it would be too much for the memory of maintain.
const MOST: usize = 24 << 20;
/// The bytes between two places where a file can end.
const STEP: usize = 2 << 20;

/// Of an insert: one part of the disk for so many rows, and not one for each thread, so its memory has a bound. The text
/// index takes as long as all else together (13 s against 22 s for 244 MB): a merge builds it, or maintain by month.
pub(super) const LOAD: &str = "max_threads = 1, max_insert_threads = 1, min_insert_block_size_rows = 500000, \
                    min_insert_block_size_bytes = 134217728, \
                    exclude_materialize_skip_indexes_on_insert = 'search_text'";

/// A table as the engine has it now.
#[derive(Clone, Debug, Default)]
pub(super) struct Shape {
    pub table: String,
    /// The columns that have a value of their own, with their types.
    pub columns: Vec<(String, String)>,
    order: String,
    /// The expression of its partitions; empty: it has one.
    pub partition: String,
    /// The day on which a row was written, as an expression over `columns`; `None`: the rows do not say it.
    pub insert_day: Option<String>,
    /// Equal rows become one, so the same file can be loaded twice.
    pub joins: bool,
    /// What it takes on the disk.
    bytes: u64,
}

impl Shape {
    pub(super) async fn of(store: &Store, table: &str) -> Result<Shape, Error> {
        #[derive(clickhouse::Row, serde::Deserialize)]
        struct Said {
            order: String,
            partition: String,
            engine: String,
            bytes: u64,
            /// Name, type, kind of its default, and the default.
            columns: Vec<(String, String, String, String)>,
        }
        let Said {
            order,
            partition,
            engine,
            bytes,
            columns,
        } = store
            .clickhouse()
            .query(
                "SELECT sorting_key AS order, partition_key AS partition, engine, ifNull(total_bytes, 0) AS bytes, \
                   (SELECT groupArray((name, type, toString(default_kind), default_expression)) FROM ( \
                      SELECT name, type, default_kind, default_expression FROM system.columns \
                      WHERE database = currentDatabase() AND table = ? ORDER BY position)) AS columns \
                 FROM system.tables WHERE database = currentDatabase() AND name = ?",
            )
            .bind(table)
            .bind(table)
            .fetch_one()
            .await
            .map_err(ch_error(format!("read the form of {table}")))?;
        let column = |name: &str| columns.iter().find(|(n, ..)| n == name);
        let day = column("insert_day").map(|(name, _, kind, default)| match kind.as_str() {
            "ALIAS" => default.clone(),
            _ => name.clone(),
        });
        let at = column("at").map(|(name, ..)| format!("toUInt16(toDate({name}, 'UTC'))"));
        Ok(Shape {
            table: table.to_owned(),
            insert_day: day.or(at),
            joins: !matches!(engine.as_str(), "MergeTree" | "SummingMergeTree"),
            columns: columns
                .into_iter()
                .filter(|(_, _, kind, _)| !matches!(kind.as_str(), "ALIAS" | "MATERIALIZED"))
                .map(|(name, of, ..)| (name, of))
                .collect(),
            order,
            partition,
            bytes,
        })
    }

    /// The type of the column `name`; `None`: the table has none of it, or it works it out.
    fn type_of(&self, name: &str) -> Option<&str> {
        let column = self.columns.iter().find(|(n, _)| n == name);
        column.map(|(_, t)| t.as_str())
    }

    /// The columns that `into` has too.
    pub(super) fn shared_with(&self, into: &Shape) -> Vec<String> {
        let names = self.columns.iter().map(|(name, _)| name);
        names
            .filter(|n| into.type_of(n).is_some())
            .cloned()
            .collect()
    }

    /// The columns of `rows` that this table does not have: a later version wrote them, and loading the others alone would
    /// lose them in silence.
    pub(super) fn unknown<'r>(&self, rows: &'r Rows) -> Vec<&'r str> {
        let names = rows.columns.iter().map(String::as_str);
        names.filter(|n| self.type_of(n).is_none()).collect()
    }
}

/// Rows that go out together.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stretch<'a> {
    pub from: &'a Shape,
    /// The table that they come back into: of the tray that of the record. Only its columns go out.
    pub into: &'a Shape,
    pub which: Which,
}

/// Which rows of a table. Days are counted from 1970.
#[derive(Clone, Copy, Debug)]
pub(super) enum Which {
    All,
    Partition(u32),
    /// Of a partition those of the epochs before this day.
    Before(u32, i64),
    /// What the tray got on this day, and its epochs whole: what one wrote after midnight is in a later partition.
    Day(i64),
    /// Those of the count of this number.
    Count(u32),
}

impl Which {
    /// The partition that has all of them, or nearly.
    fn partition(self) -> Option<i64> {
        match self {
            Which::Partition(p) | Which::Before(p, _) => Some(i64::from(p)),
            Which::Day(day) => Some(day),
            Which::All | Which::Count(_) => None,
        }
    }

    /// The condition over the rows of `from`; `None`: no row stays out.
    fn condition(self, from: &Shape) -> Option<String> {
        let day = from.insert_day.as_deref().unwrap_or("0");
        Some(match self {
            Which::All => return None,
            Which::Partition(p) => format!("_partition_id = '{p}'"),
            Which::Before(p, before) => format!("_partition_id = '{p}' AND {day} < {before}"),
            // The first part is what the engine skips whole partitions by.
            Which::Day(d) => {
                format!("_partition_id >= '{d}' AND (_partition_id = '{d}' OR {day} <= {d})")
            }
            Which::Count(number) => format!("number = {number}"),
        })
    }
}

/// Writes the rows of `stretch` into the files of `draft`. Rows that come meanwhile are in them or not.
pub(super) async fn save(
    store: &Store,
    draft: &Draft<'_>,
    stretch: Stretch<'_>,
) -> Result<Rows, Error> {
    let Stretch { from, into, .. } = stretch;
    let columns = from.shared_with(into);
    let Steps { key, ends } = steps(store, from, stretch.which.partition()).await?;
    let mut all = Rows {
        table: into.table.clone(),
        columns,
        rows: 0,
        files: Vec::new(),
    };
    // The place of the next file among the steps, and how many of them it takes. The rows of one count are few in each step,
    // so its first file takes all.
    let few = matches!(stretch.which, Which::Count(_));
    let (mut at, mut take) = (0_usize, if few { ends.len() + 1 } else { FILE / STEP });
    loop {
        let (after, upto) = (at.checked_sub(1).map(|i| &ends[i]), ends.get(at + take - 1));
        let bounds = [(after, '>'), (upto, '<')];
        let bounds = bounds.map(|(end, side)| end.map(|end| beside(&key, end, side)));
        let sql = select(&stretch, &all.columns, bounds);
        let Some((bytes, rows)) =
            file(store, &sql, if take > 1 { MOST } else { usize::MAX }).await?
        else {
            take /= 2;
            continue;
        };
        let size = bytes.len();
        // A Parquet file with no row has bytes all the same.
        if rows > 0 {
            let name = file_name(&into.table, all.files.len(), "parquet");
            all.files.push(draft.put(name, bytes.into()).await?);
            all.rows += rows;
        }
        if upto.is_none() {
            return Ok(all);
        }
        at += take;
        take = next_take(take, size);
    }
}

/// `events-0001.parquet`: the files of a table, in their order.
pub(super) fn file_name(table: &str, before: usize, ends: &str) -> String {
    format!("{table}-{:04}.{ends}", before + 1)
}

/// How many steps the next file takes, when one of `take` steps had `bytes`: as many as give a file of `FILE`.
fn next_take(take: usize, bytes: usize) -> usize {
    (take * FILE / bytes.max(1)).max(1)
}

/// Where a file can end.
#[derive(Default)]
struct Steps {
    /// The columns or expressions of the index, with their types.
    key: Vec<(String, String)>,
    /// A value of `key` for each `STEP` of the disk, in order: each part of it as the hex of its text, as the bytes of an id are
    /// no text. It stands for the first row of a granule.
    ends: Vec<Vec<String>>,
}

/// An answer of `DESCRIBE`: the name, the type, and five more.
type Described = (String, String, String, String, String, String, String);

async fn steps(store: &Store, from: &Shape, partition: Option<i64>) -> Result<Steps, Error> {
    let table = &from.table;
    if from.bytes <= count(STEP) {
        return Ok(Steps::default());
    }
    let index = store.clickhouse().query(&format!(
        "DESCRIBE mergeTreeIndex(currentDatabase(), '{table}')"
    ));
    let index: Vec<Described> = index
        .fetch_all()
        .await
        .map_err(ch_error(format!("read the index of {table}")))?;
    // The first three are of the granule: its part, its number, its rows.
    let key: Vec<_> = index.into_iter().skip(3).map(|k| (k.0, k.1)).collect();
    let names: Vec<String> = key.iter().map(|(name, _)| format!("`{name}`")).collect();
    let texts: Vec<String> = (names.iter())
        .map(|name| format!("hex(toString({name}))"))
        .collect();
    let parts = format!(
        "FROM system.parts WHERE database = currentDatabase() AND table = '{table}' AND active{}",
        partition.map_or(String::new(), |p| format!(" AND partition_id = '{p}'"))
    );
    // `place`: how far into the files of its part a granule begins, over all columns. In a part that has them all in one
    // file each counts once for each column, so only its share of the whole is used.
    let sql = format!(
        "WITH marks AS ( \
           SELECT part_name, mark_number, tuple({names}) AS at, [{texts}] AS key, \
                  arraySum(arrayMap(m -> ifNull(m.1, 0), [COLUMNS('\\\\.mark$')])) AS place \
           FROM mergeTreeIndex(currentDatabase(), '{table}', with_marks = true) \
           WHERE part_name IN (SELECT name {parts}) \
         ), granules AS ( \
           SELECT part_name, mark_number, at, key, max(place) OVER part - min(place) OVER part AS of_part, \
                  leadInFrame(place, 1, place) OVER (PARTITION BY part_name ORDER BY mark_number \
                    ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) - place AS bytes \
           FROM marks WINDOW part AS (PARTITION BY part_name) \
         ), sized AS ( \
           SELECT at, key, sum(g.bytes / greatest(of_part, 1) * p.bytes_on_disk) OVER ( \
                    ORDER BY at, part_name, mark_number ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS before \
           FROM granules AS g INNER JOIN (SELECT name, bytes_on_disk {parts}) AS p ON p.name = part_name \
         ) \
         SELECT argMin(key, at) AS cut FROM sized GROUP BY intDiv(toUInt64(before), {STEP}) AS step \
         HAVING step > 0 ORDER BY min(at)",
        names = names.join(", "),
        texts = texts.join(", "),
    );
    let mut ends: Vec<Vec<String>> = store
        .job_query(&sql, "save.cut")?
        .fetch_all()
        .await
        .map_err(ch_error(format!("read where to cut {table}")))?;
    ends.dedup();
    Ok(Steps { key, ends })
}

/// The statement of one file: the rows inside both `bounds`.
fn select(stretch: &Stretch<'_>, columns: &[String], bounds: [Option<String>; 2]) -> String {
    let from = stretch.from;
    let conditions = [stretch.which.condition(from)].into_iter().chain(bounds);
    let conditions: Vec<String> = conditions.flatten().collect();
    format!(
        "SELECT {} FROM `{}`{}{}{}",
        quoted(columns),
        from.table,
        if conditions.is_empty() { "" } else { " WHERE " },
        conditions.join(" AND "),
        match from.order.as_str() {
            "" => String::new(),
            order => format!(" ORDER BY {order}"),
        }
    )
}

/// The rows whose key is above `value` (`>`), or at it and below (`<`). Column after column, as the index does not use a
/// comparison of two tuples (tried on 26.8: 1,057 of 1,057 granules, and 271 with this).
fn beside(key: &[(String, String)], value: &[String], side: char) -> String {
    let columns = key.iter().zip(value).rev();
    let mut inner = String::new();
    for ((name, of), text) in columns {
        let is_name = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        let name = if is_name {
            format!("`{name}`")
        } else {
            name.clone()
        };
        let value = format!("CAST(unhex('{text}') AS {of})");
        inner = match (inner.as_str(), side) {
            ("", '<') => format!("{name} <= {value}"),
            ("", _) => format!("{name} {side} {value}"),
            (inner, _) => format!("({name} {side} {value} OR {name} = {value} AND {inner})"),
        };
    }
    inner
}

/// The answer of `sql` as one Parquet file, with its rows; `None` when it has more than `most` bytes.
async fn file(store: &Store, sql: &str, most: usize) -> Result<Option<(Vec<u8>, u64)>, Error> {
    let at = || ch_error("read the rows of a copy");
    // The engine ends the whole statement before the first byte comes. So no error comes inside a file, the rows are
    // counted, and the engine does not wait for the target: it gives up an answer that nobody takes for 30 s.
    let query = store
        .job_query(sql, "save.out")?
        .with_setting("wait_end_of_query", "1");
    let mut answer = query.fetch_bytes("Parquet").await.map_err(at())?;
    let mut bytes = Vec::with_capacity(MOST);
    while let Some(block) = answer.next().await.map_err(at())? {
        if bytes.len() + block.len() > most {
            return Ok(None);
        }
        bytes.extend_from_slice(&block);
    }
    let rows = answer.summary().and_then(|s| s.result_rows());
    let rows = rows.ok_or_else(|| Error::BackupFailed {
        detail: "ClickHouse did not say how many rows it gave".to_owned(),
        fix: "the next night saves them again".to_owned(),
    })?;
    Ok(Some((bytes, rows)))
}

/// Loads `bytes`, a file of `columns`, into the table `into`: the rows that `keep` keeps, a condition over them, or all.
/// Parquet has its directory at the end, so the engine reads no row before the last byte came.
pub(super) async fn load(
    store: &Store,
    into: &Shape,
    columns: &[String],
    keep: &[String],
    bytes: bytes::Bytes,
) -> Result<(), Error> {
    const PIECE: usize = 1 << 20;
    let typed: Vec<String> = columns
        .iter()
        .filter_map(|name| Some(format!("`{name}` {}", into.type_of(name)?)))
        .collect();
    let typed = typed.join(", ").replace('\\', "\\\\").replace('\'', "\\'");
    let sql = format!(
        "INSERT INTO `{}` ({columns}) SELECT {columns} FROM input('{typed}'){}{} SETTINGS {LOAD} FORMAT Parquet",
        into.table,
        if keep.is_empty() { "" } else { " WHERE " },
        keep.join(" AND "),
        columns = quoted(columns),
    );
    let sent = store.job_insert(&sql, "save.in", |mut insert| {
        let bytes = bytes.clone();
        async move {
            // In pieces, as the client packs each one into a second place.
            for from in (0..bytes.len()).step_by(PIECE) {
                let upto = bytes.len().min(from + PIECE);
                insert.send(bytes.slice(from..upto)).await?;
            }
            insert.end().await
        }
    });
    sent.await
}

pub(super) fn quoted(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests;
