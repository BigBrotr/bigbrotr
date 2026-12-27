//! The text index of `events` and its column, both named `search_text` (docs/spec/config.md#search): their state, read
//! from the engine, and the statements that take the engine to the values of `[search]`. Each one can run again, so a
//! maintain that stopped at any step goes on from what the engine says.
//!
//! The expression of the column gives the content of the kinds of the search, whoever writes a row, and its comment names
//! these kinds: the engine writes an expression in a form of its own, so the comment is what `on` compares. Two settings
//! keep the data of the index out of the parts: the one of the table for a merge, and the one of the user `collect` for
//! its inserts. The one of the user is also the mark of a build that is not done: it goes last.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{IndexStep, SearchSurface, StopReason, TextIndexStop};
use bigbrotr_core::{Kind, KindRuns};

use crate::ops::compact;
use crate::{Error, Store, calendar, ch_error, disk};

/// The setting of the table: a merge neither builds nor keeps the index.
const ON_MERGE: &str = "exclude_materialize_skip_indexes_on_merge";
/// The setting of the user `collect`: its inserts do not build the index.
pub(crate) const ON_INSERT: &str = "exclude_materialize_skip_indexes_on_insert";
/// The mutations of a build that are not done.
const BUILDS: &str = "database = currentDatabase() AND table = 'events' AND NOT is_done \
                      AND position(command, 'MATERIALIZE INDEX search_text') > 0";
/// An insert into `events`, by the text of a query: `tables` also has what an insert reads, and it is empty for one that
/// failed before its first block.
const INSERTS: &str = "query_kind = 'Insert' AND current_database = currentDatabase() \
                       AND match(replaceAll(query, '`', ''), '^INSERT +INTO +events[ (]')";
/// Between two reads of the engine while a clear, an insert, or a build that an earlier maintain started goes on.
const WAIT: Duration = Duration::from_secs(1);

/// How far back `failed` reads the logs: more than the time from a tick of maintain to the next one.
const LOOK_BACK: Duration = Duration::from_secs(600);
/// `MEMORY_LIMIT_EXCEEDED` of ClickHouse.
const OUT_OF_MEMORY: u32 = 241;
/// The engine counts an error when it happens, and writes the row of a log when the statement has ended: a look at the
/// logs this long after the newest error has every row of it (start value).
const LOGGED: i64 = 60;

/// The memory errors that the engine counted since its start, of any statement or merge: it holds them in memory, so a
/// read of them costs nothing beside one of the logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, clickhouse::Row)]
pub struct MemoryErrors {
    pub count: u64,
    /// The time of the newest one, Unix seconds by the clock of the engine; 0 with none.
    pub last_s: i64,
    /// The time of this read, by the same clock.
    pub read_s: i64,
}

impl MemoryErrors {
    /// Whether the logs can have a row that the look after the read `looked` did not find.
    fn can_have_more_than(self, looked: Option<MemoryErrors>) -> bool {
        looked.is_none_or(|l| {
            // After a start of the engine the count begins again, and can come to the same number.
            (l.count, l.last_s) != (self.count, self.last_s)
                || (l.count > 0 && l.read_s - l.last_s <= LOGGED)
        })
    }
}

/// What the engine says of the index.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, clickhouse::Row)]
pub struct Reading {
    /// The kinds whose content the column holds, as [`KindRuns`] writes them; empty with none.
    kinds: String,
    /// The table setting names the index.
    merges_exclude: bool,
    /// The setting of the user `collect` names the index.
    inserts_exclude: bool,
    /// The mutations that build the index and are not done.
    builds: u64,
    /// The mutations that clear the index and are not done.
    clears: u64,
    /// The bytes of the index in the active parts.
    bytes: u64,
    /// The partitions of `events`.
    partitions: u64,
}

impl Reading {
    /// `surfaces.search` of `bigbrotr.meta/1`, but for the stop for memory, which clears the index too.
    pub fn state(&self) -> SearchSurface {
        if self.merges_exclude {
            SearchSurface::Disabled
        } else if self.builds > 0 || self.inserts_exclude {
            SearchSurface::Building
        } else {
            SearchSurface::Ready
        }
    }

    /// Nothing writes the column or the index, and no part holds the index.
    pub fn is_off(&self) -> bool {
        let is_excluded = self.merges_exclude && self.inserts_exclude;
        is_excluded && self.kinds.is_empty() && self.builds == 0 && self.bytes == 0
    }

    /// Parts can hold the column or the index, and nothing clears them yet.
    fn is_to_clear(&self) -> bool {
        self.clears == 0 && (self.bytes > 0 || !self.kinds.is_empty())
    }
}

/// The partitions that have the index while it is built: all from `oldest` to `newest`. The ids of the partitions of
/// `events` sort as their times: `0` holds what is before 2020, `1` what is from 2040 on, and a month is `YYYYMM`; but
/// `1` is before the months, so it is built after them (docs/spec/data.md#events).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    pub newest: String,
    pub oldest: String,
}

impl Built {
    /// `built` with the partition `id` too.
    pub fn with(built: Option<Built>, id: String) -> Built {
        match built {
            None => Built {
                newest: id.clone(),
                oldest: id,
            },
            Some(built) => Built {
                newest: built.newest.max(id.clone()),
                oldest: built.oldest.min(id),
            },
        }
    }

    /// The first second from which on every month is built, Unix seconds.
    pub fn from(&self) -> u64 {
        // The partition of 2040 and later is built after the last month.
        let of = |id: &str| id.parse().map_or(0, |v| calendar::partition_bounds(v).0);
        match self.oldest.as_str() {
            "1" => calendar::partition_bounds(0).1,
            id => of(id),
        }
    }

    /// What a build had reached that said `from` and whose maintain is gone: with no partition newer than its first one,
    /// for a month that came since is small.
    pub fn until(from: u64) -> Built {
        Built {
            newest: "9".to_owned(),
            oldest: calendar::partition(from).to_string(),
        }
    }
}

/// The index of the database of a store.
pub struct TextIndex<'a> {
    store: &'a Store,
    /// The user of the inserts of collect: `collect`, but in a test database that has a user for itself, that one: the
    /// setting of a user holds for every database of the server. Its name is one that only the test kit makes
    /// (docs/spec/code.md#test-numbers), so no user that an operator adds is taken for it.
    collect: String,
}

impl<'a> TextIndex<'a> {
    pub async fn of(store: &'a Store) -> Result<TextIndex<'a>, Error> {
        let collect = store
            .clickhouse()
            .query(
                "SELECT ifNull(any(user_name), 'collect') FROM system.grants \
                 WHERE database = currentDatabase() AND match(user_name, '^t_u[0-9]+_collect$')",
            )
            .fetch_one()
            .await
            .map_err(ch_error("read the user of collect"))?;
        Ok(TextIndex { store, collect })
    }

    pub async fn read(&self) -> Result<Reading, Error> {
        const EVENTS: &str = "database = currentDatabase() AND table = 'events'";
        // A subquery gives a `Nullable`, also for a count.
        let number = |select: String| format!("ifNull((SELECT {select}), 0)");
        let kinds = format!(
            "ifNull((SELECT comment FROM system.columns WHERE {EVENTS} AND name = 'search_text'), '')"
        );
        let merges_exclude = number(format!(
            "count() FROM system.tables WHERE database = currentDatabase() AND name = 'events' \
             AND position(engine_full, '{ON_MERGE} = \\'search_text\\'') > 0"
        ));
        let inserts_exclude = number(format!(
            "count() FROM system.settings_profile_elements \
             WHERE user_name = ? AND setting_name = '{ON_INSERT}' AND value = 'search_text'"
        ));
        let builds = number(format!("count() FROM system.mutations WHERE {BUILDS}"));
        let clears = number(format!(
            "count() FROM system.mutations \
             WHERE {EVENTS} AND NOT is_done AND position(command, 'CLEAR INDEX search_text') > 0"
        ));
        let bytes = number(format!(
            "sum(data_compressed_bytes) FROM system.data_skipping_indices \
             WHERE {EVENTS} AND name = 'search_text'"
        ));
        let partitions = number(format!(
            "uniqExact(partition_id) FROM system.parts WHERE {EVENTS} AND active"
        ));
        self.store
            .clickhouse()
            .query(&format!(
                "SELECT {kinds} AS kinds, toBool({merges_exclude}) AS merges_exclude, toBool({inserts_exclude}) AS inserts_exclude, \
                 {builds} AS builds, {clears} AS clears, {bytes} AS bytes, {partitions} AS partitions"
            ))
            .bind(&self.collect)
            .fetch_one()
            .await
            .map_err(ch_error("read the state of the text index"))
    }

    /// Takes the index and its column out: no build runs, no merge and no insert of collect writes them, and their data is
    /// cleared in the background. An insert that began before it can leave a part with the index: the next call clears it.
    pub async fn off(&self) -> Result<Reading, Error> {
        let r = self.read().await?;
        if r.builds > 0 {
            self.end().await?;
        }
        if !r.merges_exclude {
            self.run(&format!(
                "ALTER TABLE events MODIFY SETTING {ON_MERGE} = 'search_text'"
            ))
            .await?;
        }
        if !r.inserts_exclude {
            self.exclude_inserts().await?;
        }
        if r.is_to_clear() {
            self.clear().await?;
        }
        if !r.kinds.is_empty() {
            self.set_column("''", "").await?;
        }
        if r.is_off() {
            return Ok(r);
        }
        self.read().await
    }

    /// Lets the inserts fill the column with the content of `kinds`, and the merges build the index. `building` until
    /// `build` has run over the partitions; with none, the index is `ready` at once.
    pub async fn on(&self, kinds: &KindRuns) -> Result<Reading, Error> {
        let r = self.read().await?;
        let names = kinds.to_string();
        let is_of_others = r.kinds != names;
        if r.merges_exclude || is_of_others {
            if !r.inserts_exclude {
                self.exclude_inserts().await?;
            }
            if is_of_others {
                if r.builds > 0 {
                    self.end().await?;
                }
                // A build passes over a part that has an index, so none may stay of the kinds before.
                if r.is_to_clear() {
                    self.inserts_end().await?;
                    self.clear().await?;
                }
                self.set_column(&content_of(kinds), &names).await?;
            }
            if r.merges_exclude {
                self.run(&format!("ALTER TABLE events RESET SETTING {ON_MERGE}"))
                    .await?;
            }
        } else if r.state() == SearchSurface::Ready {
            return Ok(r);
        }
        if r.partitions == 0 {
            self.built().await?;
        }
        self.read().await
    }

    pub async fn memory_errors(&self) -> Result<MemoryErrors, Error> {
        self.store
            .clickhouse()
            .query(&format!(
                "SELECT sum(value) AS count, toInt64(toUnixTimestamp(max(last_error_time))) AS last_s, \
                 toInt64(toUnixTimestamp(now())) AS read_s FROM system.errors WHERE code = {OUT_OF_MEMORY}"
            ))
            .fetch_one()
            .await
            .map_err(ch_error("read the memory errors"))
    }

    /// The first insert into `events`, merge of it or build of the index that failed on memory since `since`, and in the
    /// last 10 minutes: the engine writes the inserts into `query_log`, the others into `part_log`. A statistics job that
    /// reads `events` is none: it cuts its slice when that fails on memory. `looked` is the read of the errors before the
    /// last look at the logs. With no error after it the logs are not read, which would write them to the disk first.
    pub async fn failed(
        &self,
        since: SystemTime,
        looked: &mut Option<MemoryErrors>,
    ) -> Result<Option<TextIndexStop>, Error> {
        // Before the logs: an error that comes after this read is of the next look.
        let errors = self.memory_errors().await?;
        if !errors.can_have_more_than(*looked) {
            return Ok(None);
        }
        let failed = self.failed_in_the_logs(since).await?;
        *looked = Some(errors);
        Ok(failed)
    }

    async fn failed_in_the_logs(&self, since: SystemTime) -> Result<Option<TextIndexStop>, Error> {
        // The logs are written some seconds late, and a new server has no table of a log before its first flush.
        self.run("SYSTEM FLUSH LOGS query_log, part_log").await?;
        let from = since.max(SystemTime::now() - LOOK_BACK);
        let from = from.duration_since(UNIX_EPOCH).unwrap_or_default();
        // To the microsecond: a failure in the second of `since`, but before it, is one of the time before a restart.
        let window = format!(
            "event_date >= toDate({}) AND event_time_microseconds >= fromUnixTimestamp64Micro({})",
            from.as_secs(),
            from.as_micros()
        );
        let first: Option<(String, i64)> = self
            .store
            .clickhouse()
            .query(&format!(
                "SELECT step, toUnixTimestamp64Milli(at) FROM (\
                 SELECT if(event_type = 'MergeParts', 'merge', 'build') AS step, \
                 event_time_microseconds AS at FROM system.part_log \
                 WHERE {window} AND database = currentDatabase() AND table = 'events' \
                 AND event_type IN ('MergeParts', 'MutatePart') AND error = {OUT_OF_MEMORY} \
                 UNION ALL \
                 SELECT 'insert', event_time_microseconds FROM system.query_log \
                 WHERE {window} AND type IN ('ExceptionBeforeStart', 'ExceptionWhileProcessing') \
                 AND exception_code = {OUT_OF_MEMORY} AND {INSERTS}\
                 ) ORDER BY at LIMIT 1"
            ))
            .fetch_optional()
            .await
            .map_err(ch_error("read the failed writes of the text index"))?;
        Ok(first.map(|(step, at_ms)| TextIndexStop {
            reason: StopReason::Memory,
            step: match step.as_str() {
                "merge" => IndexStep::Merge,
                "build" => IndexStep::Build,
                _ => IndexStep::Insert,
            },
            at_ms,
        }))
    }

    /// The partitions of `events` that `built` does not hold, in the order of the build, each with its rows, and the rows
    /// of all: the newest month first, because a search asks for what is new. A partition that came since the first one
    /// was built goes last: it is small, and a search reads it in full until then.
    pub async fn left(&self, built: Option<&Built>) -> Result<(Vec<(String, u64)>, u64), Error> {
        let all: Vec<(String, u64)> = self
            .store
            .clickhouse()
            .query(
                "SELECT partition_id, sum(rows) FROM system.parts \
                 WHERE database = currentDatabase() AND table = 'events' AND active \
                 GROUP BY partition_id ORDER BY partition_id DESC",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the partitions of the text index"))?;
        let rows = all.iter().map(|(_, rows)| rows).sum();
        let Some(built) = built else {
            return Ok((all, rows));
        };
        let (newer, older): (Vec<_>, Vec<_>) = all
            .into_iter()
            .filter(|(id, _)| *id < built.oldest || *id > built.newest)
            .partition(|(id, _)| *id > built.newest);
        Ok((older.into_iter().chain(newer).collect(), rows))
    }

    /// The free space that the build of the partition `id` misses now; `None` when there is room.
    pub async fn missing(&self, id: &str) -> Result<Option<u64>, Error> {
        let bytes: u64 = self
            .store
            .clickhouse()
            .query(
                "SELECT sum(bytes_on_disk) FROM system.parts \
                 WHERE database = currentDatabase() AND table = 'events' AND active AND partition_id = ?",
            )
            .bind(id)
            .fetch_one()
            .await
            .map_err(ch_error("read the size of a partition of the text index"))?;
        Ok(misses(bytes, disk::volume(self.store).await?.free))
    }

    /// Fills the column in the partition `id`, builds the index in its parts that lack it, and waits for the end. One
    /// build runs at a time: the memory of two is that of both. So a build that an earlier maintain started ends first. So
    /// does a clear: the engine takes a build behind it into the same mutation of a part, which then has no index. So does
    /// each insert: one that began before the last change of the column can write the kinds before.
    pub async fn build(&self, id: &str) -> Result<(), Error> {
        loop {
            let r = self.read().await?;
            if r.builds == 0 && r.clears == 0 {
                break;
            }
            tokio::time::sleep(WAIT).await;
        }
        self.inserts_end().await?;
        self.store
            .clickhouse()
            .query(
                "ALTER TABLE events MATERIALIZE COLUMN search_text IN PARTITION ID ?, \
                 MATERIALIZE INDEX search_text IN PARTITION ID ?",
            )
            .bind(id)
            .bind(id)
            .with_setting("mutations_sync", "1")
            .execute()
            .await
            .map_err(ch_error(format!(
                "build the text index of the partition {id}"
            )))
    }

    /// Every partition is built: the inserts of collect build the index of their parts, and the index is `ready`.
    pub async fn built(&self) -> Result<(), Error> {
        self.alter_collect(&format!("DROP SETTINGS {ON_INSERT}"))
            .await
    }

    /// Ends the builds that run in the engine, which goes on with one after its client is gone.
    pub async fn end(&self) -> Result<(), Error> {
        self.run(&format!("KILL MUTATION WHERE {BUILDS} SYNC"))
            .await
    }

    /// Waits until the inserts into `events` that run now are done.
    async fn inserts_end(&self) -> Result<(), Error> {
        let running = async |of: &[String]| {
            let read = self.store.clickhouse().query(&format!(
                "SELECT query_id FROM system.processes WHERE {INSERTS} AND (empty(?) OR has(?, query_id))"
            ));
            let read = read.bind(of).bind(of).fetch_all::<String>().await;
            read.map_err(ch_error("read the inserts into events"))
        };
        let mut left = running(&[]).await?;
        while !left.is_empty() {
            tokio::time::sleep(WAIT).await;
            left = running(&left).await?;
        }
        Ok(())
    }

    /// Clears the column and the index in every part, in the background.
    async fn clear(&self) -> Result<(), Error> {
        // The engine waits by default until every part is cleared, so also for the merges that run.
        self.store
            .clickhouse()
            .query("ALTER TABLE events CLEAR INDEX search_text, CLEAR COLUMN search_text")
            .with_setting("alter_sync", "0")
            .execute()
            .await
            .map_err(ch_error("clear the text index"))
    }

    async fn set_column(&self, content: &str, kinds: &str) -> Result<(), Error> {
        self.run(&format!(
            "ALTER TABLE events MODIFY COLUMN search_text String MATERIALIZED {content} COMMENT '{kinds}' CODEC(ZSTD(3))"
        ))
        .await
    }

    async fn exclude_inserts(&self) -> Result<(), Error> {
        self.alter_collect(&format!("MODIFY SETTINGS {ON_INSERT} = 'search_text'"))
            .await
    }

    async fn alter_collect(&self, change: &str) -> Result<(), Error> {
        self.run(&format!("ALTER USER `{}` {change}", self.collect))
            .await
    }

    async fn run(&self, sql: &str) -> Result<(), Error> {
        self.store
            .clickhouse()
            .query_raw(sql)
            .execute()
            .await
            .map_err(ch_error(format!("switch the text index: {sql}")))
    }
}

/// What the build of a partition of `bytes` misses at `free` bytes, by the rule of a compaction. The engine does not start
/// the mutation of a part above `free` / 1.1 and gives no error (measured on 26.8.73), so the build would wait for space
/// with no end, and with it each other heavy job, the backup too.
fn misses(bytes: u64, free: u64) -> Option<u64> {
    let missing = compact::room(bytes).saturating_sub(free);
    (missing > 0).then_some(missing)
}

/// The content of the kinds `kinds`, in SQL over a row of `events`.
fn content_of(kinds: &KindRuns) -> String {
    if *kinds == KindRuns::all() {
        return "content".to_owned();
    }
    let (single, ranges): (Vec<&[u16; 2]>, Vec<_>) = kinds.runs().iter().partition(|[a, b]| a == b);
    let single: Vec<String> = single.iter().map(|[k, _]| k.to_string()).collect();
    let single = (!single.is_empty()).then(|| format!("kind IN ({})", single.join(", ")));
    let ranges = ranges
        .iter()
        .map(|[a, b]| format!("kind BETWEEN {a} AND {b}"));
    let is_one: Vec<String> = single.into_iter().chain(ranges).collect();
    format!("if({}, content, '')", is_one.join(" OR "))
}

/// The text that the index of an archive reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, clickhouse::Row)]
pub struct Content {
    /// The bytes of the content, compressed.
    pub compressed: u64,
    /// Those of the part of `events` with the most text, uncompressed.
    pub largest: u64,
}

/// The text of `kinds`: their share, by the bytes of `kind_day`, of the column `content`, which holds that of each kind
/// with `is_stored`. `None` while no part of `events` gives the size of its text, for ClickHouse has none for a compact
/// part, below 10 MB, or before the first day of `kind_day`.
pub async fn content(
    store: &Store,
    kinds: &KindRuns,
    is_stored: impl Fn(Kind) -> bool,
) -> Result<Option<Content>, Error> {
    let ch = store.clickhouse();
    let content: Content = ch
        .query(
            "SELECT sum(column_data_compressed_bytes) AS compressed, max(column_data_uncompressed_bytes) AS largest \
             FROM system.parts_columns \
             WHERE database = currentDatabase() AND table = 'events' AND active AND column = 'content'",
        )
        .fetch_one()
        .await
        .map_err(ch_error("read the text of the archive"))?;
    let of_kinds: Vec<(u16, u64)> = ch
        .query("SELECT kind, sum(bytes) FROM kind_day FINAL GROUP BY kind")
        .fetch_all()
        .await
        .map_err(ch_error("read the text of each kind"))?;
    let stored = of_kinds.iter().map(|(k, bytes)| (Kind(*k), *bytes));
    let stored = stored.filter(|(k, _)| is_stored(*k));
    let (mut all, mut read) = (0u128, 0u128);
    for (kind, bytes) in stored {
        all += u128::from(bytes);
        if kinds.contains(kind) {
            read += u128::from(bytes);
        }
    }
    if content.largest == 0 || all == 0 {
        return Ok(None);
    }
    let share = |bytes: u64| u64::try_from(u128::from(bytes) * read / all).unwrap_or(bytes);
    Ok(Some(Content {
        compressed: share(content.compressed),
        largest: share(content.largest),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::{PartitionSize, auto_value, thresholds};

    // Property (docs/spec/config.md#search-guard): maintain looks at the logs at its first tick, when the count or the time
    // of the newest memory error moved, and at each tick until the look was 60 s after that error, as the engine can count
    // it before it logs it; else never. A failed look counts for none. Source of truth: the ticks written here.
    #[test]
    fn a_look_for_each_new_error() {
        let read = |count, last_s, read_s| MemoryErrors {
            count,
            last_s,
            read_s,
        };
        let mut looked = None;
        let ticks = [
            (read(0, 0, 1_000), true),
            (read(0, 0, 1_010), false),
            (read(0, 0, 90_000), false),
            (read(1, 90_005, 90_010), true),
            (read(1, 90_005, 90_020), true),
            (read(1, 90_005, 90_065), true),
            (read(1, 90_005, 90_066), true),
            (read(1, 90_005, 90_076), false),
            (read(3, 90_077, 90_086), true),
            (read(3, 90_077, 90_150), true),
            (read(3, 90_077, 90_160), false),
            // The engine started again: first with no error, then with as many as before.
            (read(0, 0, 90_170), true),
            (read(0, 0, 90_180), false),
            (read(3, 90_185, 90_300), true),
            (read(3, 90_185, 90_310), false),
        ];
        for (errors, looks) in ticks {
            assert_eq!(errors.can_have_more_than(looked), looks, "{errors:?}");
            if looks {
                looked = Some(errors);
            }
        }
    }

    // Property: a build does not start where the engine would leave its mutation waiting, and with `disk_free_min =
    // "auto"` the go-ahead of the governor is room enough, whatever the size of the partition. Source of truth: a part of
    // 150,394,412 bytes, for which the engine said "Current max source part size for mutation is 124779054"; the
    // history guard of docs/spec/flow.md#disk.
    #[test]
    fn room_of_a_build() {
        let free = 124_779_054 * 11 / 10;
        assert_eq!(misses(150_394_412, free), Some(210_552_176 - free));
        assert_eq!(misses(0, 0), None);
        for bytes in [1, 10_000_000_000, 34_000_000_000, 900_000_000_000] {
            let month = PartitionSize {
                table: "events".to_owned(),
                partition: "202612".to_owned(),
                parts: 1,
                bytes,
                record: true,
            };
            let guard = thresholds(auto_value(&[month])).history;
            assert_eq!(misses(bytes, guard), None, "{bytes}");
        }
    }
}
