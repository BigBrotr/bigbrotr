//! The tables of `core::questions` on the engine: how each is made, and which of its rows count. A row has the number of the
//! statement that wrote it, its fill, and counts once the table `counted` names that number. That row of `counted` is the
//! one record of how far a table is, so nothing else can say something other than the rows.

use bigbrotr_core::clock;
use bigbrotr_core::questions::Count;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
    /// That day at the start of the count of all that the numbers come from.
    pub began: u16,
    /// Of a count of all on its way: the last month of `created_at` that it has, as a partition value.
    pub month: Option<u32>,
    /// The version of the relay map.
    pub map: u32,
    /// The statement that counts (`rule`).
    pub rule: u64,
    pub fills: Vec<u64>,
    pub rows: u64,
    /// The events that did not fit in the memory of a statement.
    pub left_out: Vec<String>,
}

/// The rows of a table in `counted`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// What a reader sees; `None`: nothing is counted yet, or a part of the rows is lost.
    pub stands: Option<Counted>,
    /// A count of all on its way; `None`: there is none, or a part of its rows is lost.
    pub coming: Option<Counted>,
    /// When the newest of the two was written, Unix ms.
    at: i64,
}

#[derive(clickhouse::Row, Serialize, Deserialize)]
struct Row {
    table: String,
    state: i8,
    at: i64,
    day: u16,
    began: u16,
    month: Option<u32>,
    map: u32,
    rule: u64,
    fills: Vec<u64>,
    rows: u64,
    left_out: Vec<String>,
}

const STANDS: i8 = 1;
const COMING: i8 = 2;

/// The first bytes of the hash of the statement: the numbers of two statements do not add.
pub fn rule(count: &Count) -> u64 {
    let hash = Sha256::digest(count.insert);
    (hash.iter().take(8)).fold(0, |n, byte| n << 8 | u64::from(*byte))
}

impl Counts {
    pub async fn read(store: &Store, count: &Count) -> Result<Counts, Error> {
        let sql = "SELECT table, state, at, day, began, month, map, rule, fills, rows, left_out FROM counted FINAL \
                   WHERE table = ?";
        let rows = store.clickhouse().query(sql).bind(count.table).fetch_all();
        let rows: Vec<Row> = rows.await.map_err(ch_error("read what counts"))?;
        let mut counts = Counts::default();
        for row in rows {
            counts.at = counts.at.max(row.at);
            let here = rows_of(store, count, &row.fills).await?;
            if row.day == 0 || here != row.rows {
                continue;
            }
            let counted = Some(Counted {
                day: row.day,
                began: row.began,
                month: row.month,
                map: row.map,
                rule: row.rule,
                fills: row.fills,
                rows: row.rows,
                left_out: row.left_out,
            });
            match row.state {
                STANDS => counts.stands = counted,
                _ => counts.coming = counted,
            }
        }
        Ok(counts)
    }

    /// Writes both as they are now, in one block: a reader sees the numbers before it or those after it.
    pub async fn write(&mut self, store: &Store, count: &Count) -> Result<(), Error> {
        // Behind the last row also when the clock was set back since.
        self.at = clock::now_ms().max(self.at + 1);
        let row = |state, counted: &Option<Counted>| {
            let of = counted.clone().unwrap_or_default();
            Row {
                table: count.table.to_owned(),
                state,
                at: self.at,
                day: of.day,
                began: of.began,
                month: of.month,
                map: of.map,
                rule: of.rule,
                fills: of.fills,
                rows: of.rows,
                left_out: of.left_out,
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

/// The first month of `created_at` after `after` that has sightings, or whose sightings a removal took, as a partition value.
pub async fn next_month(store: &Store, after: Option<u32>) -> Result<Option<u32>, Error> {
    let sql = "SELECT month FROM ( \
                 SELECT toUInt32(partition) AS month FROM system.parts \
                 WHERE database = currentDatabase() AND table = 'sightings' AND active \
                 UNION ALL SELECT arrayJoin(months) FROM removed_whole) \
               WHERE month > ? OR ? ORDER BY month LIMIT 1";
    let query = store.clickhouse().query(sql);
    let month = query.bind(after.unwrap_or(0)).bind(after.is_none());
    month
        .fetch_optional()
        .await
        .map_err(ch_error("read the months of the record"))
}

/// All that removals took whole so far, as one number: another one means that one more took something.
pub async fn gone(store: &Store) -> Result<u64, Error> {
    let sql = "SELECT cityHash64(arraySort(months), arraySort(kinds)) FROM removed_whole";
    let gone = store.clickhouse().query(sql).fetch_one().await;
    gone.map_err(ch_error("read what removals took"))
}

/// The version of the relay map in the record.
pub async fn map(store: &Store) -> Result<u32, Error> {
    let sql = "SELECT max(version) FROM relay_canon";
    let map = store.clickhouse().query(sql).fetch_one().await;
    map.map_err(ch_error("read the version of the relay map"))
}

/// The statement that gives a count of all what the record cannot give any more, because a removal took it after it had
/// counted: the rows of the days `{first}` to `{last}` and of the partition `{month}`, or of each one with a null. They are
/// those that count now. When none do, as after a restore, they are the copy that the removal of `{month}` wrote: it is
/// older than the count of all, so it goes whole with its month, and a null has none.
pub fn kept(count: &Count, stands: bool) -> String {
    let table = count.table;
    let of_stands = format!(
        "SELECT {{fill:UInt64}}, {names} FROM {table} \
         WHERE fill IN ({named}) AND day BETWEEN {{first:Date}} AND {{last:Date}} \
           AND ({{month:Nullable(UInt32)}} IS NULL OR {PARTITION} = {{month:Nullable(UInt32)}}) \
           AND (has((SELECT months FROM removed_whole), {PARTITION}) \
                OR arrayExists(k -> k.1 = kind AND day <= k.2 AND (k.3 = 0 OR toYYYYMM(month) < k.3), \
                               (SELECT kinds FROM removed_whole)))",
        names = count.names(),
        named = self::stands(table),
    );
    let types: Vec<&str> = count.columns.iter().map(|(_, kind, _)| *kind).collect();
    let places: Vec<String> = (2..types.len() + 4).map(|n| format!("r.{n}")).collect();
    // No condition on a value of the copied row: the engine would look at it before the name of the table, and the row of
    // another table does not have this form.
    let of_copy = format!(
        "SELECT {{fill:UInt64}}, {places} \
         FROM (SELECT CAST(row, 'Tuple(UInt64, Date, {types}, Int64)') AS r FROM prune_stats \
               WHERE tbl = '{table}' AND row != '' AND month = {{month:Nullable(UInt32)}} \
                 AND has((SELECT months FROM removed_whole), month) \
                 AND (month, at) IN (SELECT month, max(at) FROM prune_stats \
                                     WHERE tbl = '{table}' AND row = '' GROUP BY month))",
        places = places.join(", "),
        types = types.join(", "),
    );
    let kept = if stands { of_stands } else { of_copy };
    format!("INSERT INTO {table} {kept}")
}

/// The partition value of a `month` that is a `Date`.
const PARTITION: &str =
    "multiIf(month < '2020-01-01', 0, month >= '2040-01-01', 1, toYYYYMM(month))";
