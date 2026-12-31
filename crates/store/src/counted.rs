//! The tables of `core::questions` on the engine: how each is made, and which of its rows count. A row has the number of the
//! statement that wrote it, its fill, and counts once the table `counted` names that number. That row of `counted` is the
//! one record of how far a table is, so nothing else can say something other than the rows.

use std::collections::BTreeSet;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use bigbrotr_core::clock;
use bigbrotr_core::doc::CountOfAll;
use bigbrotr_core::questions::{COUNTS, Count, Source};
use serde::{Deserialize, Serialize};

use crate::migrations::{self, fingerprint};
use crate::{Error, Store, ch_error};

/// The statement that makes the table of `count`.
pub(crate) fn table(count: &Count) -> String {
    let columns: String = (count.columns.iter())
        .map(|(name, kind, says)| format!("  {name} {kind} COMMENT '{}',\n", quoted(says)))
        .collect();
    let key: Vec<&str> = count.columns.iter().map(|(name, _, _)| *name).collect();
    format!(
        "\n-- {row}\n\
         CREATE TABLE IF NOT EXISTS {table} (\n  \
           fill UInt64 COMMENT 'The number of the statement that wrote the row: it counts once counted names it.',\n  \
           day Date COMMENT 'The UTC day on which the events came first.',\n\
         {columns}  \
           events Int64 COMMENT 'Events; below 0 it takes back what another row counted.'\n\
         ) ENGINE = MergeTree ORDER BY ({key}, day)\n\
         SETTINGS fsync_after_insert = 1, fsync_part_directory = 1, min_rows_to_fsync_after_merge = 1, \
           default_compression_codec = 'ZSTD(3)', storage_policy = 'derived';\n",
        row = count.row,
        table = count.table,
        key = key.join(", "),
    )
}

/// The statement that makes the view of `count`, its rows that count.
pub(crate) fn view(count: &Count) -> String {
    let columns: String = (count.columns.iter())
        .map(|(name, kind, says)| format!("  {name} {kind} COMMENT '{}',\n", quoted(says)))
        .collect();
    format!(
        "\nCREATE OR REPLACE VIEW bb.{table} (\n  \
           day Date COMMENT 'The UTC day on which the events came first.',\n\
         {columns}  \
           events Int64 COMMENT 'Events, to be added up: a row below 0 takes back what another one counted.'\n\
         ) AS\n\
         SELECT {names} FROM bigbrotr.{table} WHERE fill IN ({named})\n\
         COMMENT '{row}';\n",
        table = count.table,
        names = count.names(),
        named = stands(count.table).replace("counted", "bigbrotr.counted"),
        row = quoted(count.row),
    )
}

/// The numbers of the statements whose rows of `table` count, as SQL.
pub(crate) fn stands(table: &str) -> String {
    format!(
        "SELECT arrayJoin(fills) FROM counted FINAL WHERE table = '{table}' AND state = 'stands'"
    )
}

fn quoted(text: &str) -> String {
    text.replace('\'', "''")
}

/// What of a table counts, or what of a count of all is done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    /// The last closed day of which the table has all, days since 1970-01-01.
    pub day: u16,
    /// Of a count of all on its way: the last month of `created_at` that it has, as a partition value.
    pub month: Option<u32>,
    /// The version of the relay map.
    pub map: u32,
    /// The statement that counts (`rule`).
    pub rule: u64,
    pub fills: Vec<u64>,
    pub rows: u64,
    /// The number of the request that this count of all answers (`Asked`).
    pub asked: u64,
}

impl Counted {
    /// The UTC day on which the count of all began that the numbers come from: the one of its first statement.
    pub fn began(&self) -> u16 {
        let first = self
            .fills
            .first()
            .map(|fill| u16::try_from(fill >> RANDOM_BITS));
        first.and_then(Result::ok).unwrap_or(self.day)
    }
}

/// What a count of a table begins from. Two reads of it are equal when all that was read between them was whole: nobody else
/// said what counts, no removal began, and no row that counts was lost.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// What a reader sees; `None`: nothing is counted yet, or a part of the rows is lost.
    pub stands: Option<Counted>,
    /// A count of all on its way; `None`: there is none, or a part of its rows is lost.
    pub coming: Option<Counted>,
    pub asked: Asked,
    /// When the newest of the three was written, Unix ms.
    at: i64,
    /// All that removals took whole so far, as one number.
    removed: u64,
}

/// The newest request of a person for a count of all. No piece writes it, so nothing writes over it: it stands until a count
/// has answered it, whoever does that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    /// 0: nobody asked yet.
    pub number: u64,
    /// The removed months, as partition values, whose numbers no count has any more.
    pub drops: BTreeSet<u32>,
}

#[derive(Default, clickhouse::Row, Serialize, Deserialize)]
struct Row {
    table: String,
    state: i8,
    at: i64,
    day: u16,
    month: Option<u32>,
    map: u32,
    rule: u64,
    fills: Vec<u64>,
    rows: u64,
    asked: u64,
    drops: Vec<u32>,
}

const STANDS: i8 = 1;
const COMING: i8 = 2;
const ASKED: i8 = 3;

const RANDOM_BITS: u32 = 47;

/// The number of a statement that is sent at `ms`, Unix ms: its UTC day before bits of `random`, so that one of an older day
/// is smaller.
pub fn number(ms: i64, random: u64) -> u64 {
    ms.div_euclid(86_400_000).cast_unsigned() << RANDOM_BITS | random >> (u64::BITS - RANDOM_BITS)
}

/// What `count` counts, as one number: by its statement, the view that this reads, and the view of what removals took. The
/// numbers of two rules do not add.
pub fn rule(count: &Count) -> u64 {
    let removed = migrations::view("removed_whole", &[]);
    let hash = fingerprint::hash(&[count.insert, count.reads.view, &removed].join("; "));
    (hash.iter().take(8)).fold(0, |n, byte| n << 8 | u64::from(*byte))
}

impl Counts {
    pub async fn read(store: &Store, count: &Count) -> Result<Counts, Error> {
        let sql = "SELECT table, state, at, day, month, map, rule, fills, rows, asked, drops FROM counted FINAL \
                   WHERE table = ?";
        let rows = store.clickhouse().query(sql).bind(count.table).fetch_all();
        let rows: Vec<Row> = rows.await.map_err(ch_error("read what counts"))?;
        let removed = "SELECT cityHash64(arraySort(months), arraySort(kinds)) FROM removed_whole";
        let removed = store.clickhouse().query(removed).fetch_one().await;
        let mut counts = Counts {
            removed: removed.map_err(ch_error("read what removals took"))?,
            ..Counts::default()
        };
        let (mut stand, mut come) = (0, 0);
        for row in rows {
            counts.at = counts.at.max(row.at);
            if row.state == ASKED {
                counts.asked = Asked {
                    number: row.asked,
                    drops: row.drops.into_iter().collect(),
                };
                continue;
            }
            if row.day == 0 {
                continue;
            }
            let here = rows_of(store, count, &row.fills).await?;
            let counted = Some(Counted {
                day: row.day,
                month: row.month,
                map: row.map,
                rule: row.rule,
                fills: row.fills,
                rows: row.rows,
                asked: row.asked,
            });
            match row.state {
                STANDS => (counts.stands, stand) = (counted, here),
                _ => (counts.coming, come) = (counted, here),
            }
        }
        Ok(counts.whole(stand, come))
    }

    /// These, when the table has `stand` and `come` rows of what stands and of what comes. A count of all takes from what
    /// stands the numbers of the removed months, so when a part of that is lost it begins again, by their copies.
    pub fn whole(mut self, stand: u64, come: u64) -> Counts {
        let is_lost = |of: &Option<Counted>, here| of.as_ref().is_some_and(|of| of.rows != here);
        if is_lost(&self.stands, stand) {
            (self.stands, self.coming) = (None, None);
        }
        if is_lost(&self.coming, come) {
            self.coming = None;
        }
        self
    }

    /// Asks for a count of all, without the numbers of the removed months `drops`: they are gone for good, also when a
    /// later request comes before a count has answered this one.
    pub async fn ask(store: &Store, count: &Count, drops: &[u32]) -> Result<(), Error> {
        let mut counts = Counts::read(store, count).await?;
        counts.asked.drops.extend(drops);
        let asked = Row {
            table: count.table.to_owned(),
            state: ASKED,
            at: counts.next_at(),
            asked: number(clock::now_ms(), RandomState::new().hash_one(drops)),
            drops: counts.asked.drops.into_iter().collect(),
            ..Row::default()
        };
        let sent = store
            .clickhouse()
            .insert::<Row>("counted", &[&asked], &[])
            .await;
        sent.map_err(ch_error(format!("ask for a count of {}", count.table)))
    }

    /// The time of a new row: behind the last one also when the clock was set back since.
    fn next_at(&self) -> i64 {
        clock::now_ms().max(self.at + 1)
    }

    /// Writes what stands and what comes, in one block: a reader sees the numbers before it or those after it.
    pub async fn write(&mut self, store: &Store, count: &Count) -> Result<(), Error> {
        self.at = self.next_at();
        let row = |state, counted: &Option<Counted>| {
            let of = counted.clone().unwrap_or_default();
            Row {
                table: count.table.to_owned(),
                state,
                at: self.at,
                day: of.day,
                month: of.month,
                map: of.map,
                rule: of.rule,
                fills: of.fills,
                rows: of.rows,
                asked: of.asked,
                drops: Vec::new(),
            }
        };
        let (stands, coming) = (row(STANDS, &self.stands), row(COMING, &self.coming));
        let sent = store
            .clickhouse()
            .insert::<Row>("counted", &[&stands, &coming], &[])
            .await;
        sent.map_err(ch_error(format!("say what of {} counts", count.table)))
    }
}

/// How many rows the statements `fills` have in the table of `count`.
pub async fn rows_of(store: &Store, count: &Count, fills: &[u64]) -> Result<u64, Error> {
    let sql = format!("SELECT count() FROM {} WHERE fill IN ?", count.table);
    let rows = store.clickhouse().query(&sql).bind(fills).fetch_one();
    rows.await
        .map_err(ch_error(format!("count the rows of {}", count.table)))
}

/// Deletes the rows of `count` that no reader can see any more: those of a statement that began before `before`, a number as
/// it writes one, and that `counted` does not name.
pub async fn sweep(store: &Store, count: &Count, before: u64) -> Result<(), Error> {
    let unnamed = format!(
        "fill < {before} AND fill NOT IN (SELECT arrayJoin(fills) FROM counted FINAL WHERE table = '{}')",
        count.table
    );
    let ch = store.clickhouse();
    let failed = || {
        ch_error(format!(
            "delete the rows of {} that do not count",
            count.table
        ))
    };
    let sql = format!("SELECT count() FROM {} WHERE {unnamed}", count.table);
    let rows: u64 = ch.query(&sql).fetch_one().await.map_err(failed())?;
    if rows > 0 {
        let sql = format!("DELETE FROM {} WHERE {unnamed}", count.table);
        ch.query(&sql).execute().await.map_err(failed())?;
    }
    Ok(())
}

/// The months of `created_at` of a count of all, partition values in their order: those of which `source` has rows, and those
/// that a removal took.
pub async fn months(store: &Store, source: &Source) -> Result<Vec<u32>, Error> {
    let sql = "SELECT DISTINCT month FROM ( \
                 SELECT toUInt32(partition) AS month FROM system.parts \
                 WHERE database = currentDatabase() AND table = ? AND active \
                 UNION ALL SELECT arrayJoin(months) FROM removed_whole) \
               ORDER BY month";
    let months = store.clickhouse().query(sql).bind(source.table).fetch_all();
    months
        .await
        .map_err(ch_error("read the months of the record"))
}

/// The counts of all that are on their way, with the months that they have.
pub async fn counting(store: &Store) -> Result<Vec<CountOfAll>, Error> {
    let sql = "SELECT table, month FROM counted FINAL WHERE state = 'coming' AND day > toDate(0) ORDER BY table";
    let coming = store.clickhouse().query(sql).fetch_all();
    let coming: Vec<(String, Option<u32>)> = coming
        .await
        .map_err(ch_error("read what is counted from the whole record"))?;
    let mut counting = Vec::new();
    for (table, done) in coming {
        let Some(count) = COUNTS.iter().find(|count| count.table == table) else {
            continue;
        };
        let months = months(store, count.reads).await?;
        let done = months.iter().filter(|month| Some(**month) <= done).count();
        counting.push(CountOfAll {
            table,
            done: u64::try_from(done).unwrap_or(u64::MAX),
            months: u64::try_from(months.len()).unwrap_or(u64::MAX),
        });
    }
    Ok(counting)
}

/// The version of the relay map in the record.
pub async fn map(store: &Store) -> Result<u32, Error> {
    let sql = "SELECT max(version) FROM relay_canon";
    let map = store.clickhouse().query(sql).fetch_one().await;
    map.map_err(ch_error("read the version of the relay map"))
}

/// The statement that gives a count of all what a removal took from the record after it had counted: of the rows that count
/// now, those of the days `{first}` to `{last}` and of the partition `{month}`, a null: of each one.
pub fn taken_from_rows(count: &Count) -> String {
    format!(
        "INSERT INTO {table} SELECT {{fill:UInt64}}, {names} FROM {table} \
         WHERE fill IN ({named}) AND day BETWEEN {{first:Date}} AND {{last:Date}} \
           AND ({{month:Nullable(UInt32)}} IS NULL OR {PARTITION} = {{month:Nullable(UInt32)}}) \
           AND (has((SELECT months FROM removed_whole), {PARTITION}) \
                OR arrayExists(k -> k.1 = kind AND day <= k.2 AND (k.3 = 0 OR toYYYYMM(month) < k.3), \
                               (SELECT kinds FROM removed_whole)))",
        table = count.table,
        names = count.names(),
        named = stands(count.table),
    )
}

/// `taken_from_rows` when no row counts any more, as after a restore: the copy that the removal of `{month}` wrote. It is
/// older than the count of all, so it goes whole with its month, and a null has none.
pub fn taken_from_copies(count: &Count) -> String {
    let types: Vec<&str> = count.columns.iter().map(|(_, kind, _)| *kind).collect();
    let places: Vec<String> = (2..types.len() + 4).map(|n| format!("r.{n}")).collect();
    // No condition on a value of the copied row: the engine would look at it before the name of the table, and the row of
    // another table does not have this form.
    format!(
        "INSERT INTO {table} SELECT {{fill:UInt64}}, {places} \
         FROM (SELECT CAST(row, 'Tuple(UInt64, Date, {types}, Int64)') AS r FROM prune_stats \
               WHERE tbl = '{table}' AND row != '' AND month = {{month:Nullable(UInt32)}} \
                 AND has((SELECT months FROM removed_whole), month) \
                 AND (month, at) IN (SELECT month, max(at) FROM prune_stats \
                                     WHERE tbl = '{table}' AND row = '' GROUP BY month))",
        table = count.table,
        places = places.join(", "),
        types = types.join(", "),
    )
}

/// The partition value of a `month` that is a `Date`.
const PARTITION: &str =
    "multiIf(month < '2020-01-01', 0, month >= '2040-01-01', 1, toYYYYMM(month))";

#[cfg(test)]
mod tests;
