//! The text index `content_text` of `events` (docs/spec/config.md#search): its state, read from the engine, and the
//! statements that take the engine to the value of `[search] enabled`. Each one can run again, so a maintain that
//! stopped at any step goes on from what the engine says.
//!
//! Two settings keep the data of the index out of the parts: the one of the table for a merge, and the one of the user
//! `collect` for its inserts. The one of the user is also the mark of a build that is not done: it goes last.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{IndexStep, SearchSurface, StopReason, TextIndexStop};

use crate::{Error, Store, ch_error};

/// The setting of the table: a merge neither builds nor keeps the index.
const ON_MERGE: &str = "exclude_materialize_skip_indexes_on_merge";
/// The setting of the user `collect`: its inserts do not build the index.
const ON_INSERT: &str = "exclude_materialize_skip_indexes_on_insert";
/// The mutations of a build that are not done.
const BUILDS: &str = "database = currentDatabase() AND table = 'events' AND NOT is_done \
                      AND position(command, 'MATERIALIZE INDEX content_text') > 0";
/// Between two reads of `system.mutations` while a clear, or a build that an earlier maintain started, goes on.
const WAIT: Duration = Duration::from_secs(1);

/// How far back `failed` reads the logs: more than the time from a tick of maintain to the next one.
const LOOK_BACK: Duration = Duration::from_secs(600);
/// `MEMORY_LIMIT_EXCEEDED` of ClickHouse.
const OUT_OF_MEMORY: u32 = 241;

/// What the engine says of the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, clickhouse::Row)]
pub struct Reading {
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

    /// Nothing writes the index and no part holds it.
    pub fn is_off(&self) -> bool {
        self.merges_exclude && self.inserts_exclude && self.builds == 0 && self.bytes == 0
    }
}

/// The index of the database of a store.
pub struct TextIndex<'a> {
    store: &'a Store,
    /// The user of the inserts of collect: `collect`, but in a test database that has a user `<database>_collect` for
    /// itself, that one: the setting of a user holds for every database of the server.
    collect: String,
}

impl<'a> TextIndex<'a> {
    pub async fn of(store: &'a Store) -> Result<TextIndex<'a>, Error> {
        let collect = store
            .clickhouse()
            .query(
                "SELECT if((SELECT count() FROM system.users WHERE name = own) > 0, own, 'collect') \
                 FROM (SELECT concat(currentDatabase(), '_collect') AS own)",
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
        let merges_exclude = number(format!(
            "count() FROM system.tables WHERE database = currentDatabase() AND name = 'events' \
             AND position(engine_full, '{ON_MERGE} = \\'content_text\\'') > 0"
        ));
        let inserts_exclude = number(format!(
            "count() FROM system.settings_profile_elements \
             WHERE user_name = ? AND setting_name = '{ON_INSERT}' AND value = 'content_text'"
        ));
        let builds = number(format!("count() FROM system.mutations WHERE {BUILDS}"));
        let clears = number(format!(
            "count() FROM system.mutations \
             WHERE {EVENTS} AND NOT is_done AND position(command, 'CLEAR INDEX content_text') > 0"
        ));
        let bytes = number(format!(
            "sum(data_compressed_bytes) FROM system.data_skipping_indices \
             WHERE {EVENTS} AND name = 'content_text'"
        ));
        let partitions = number(format!(
            "uniqExact(partition_id) FROM system.parts WHERE {EVENTS} AND active"
        ));
        self.store
            .clickhouse()
            .query(&format!(
                "SELECT toBool({merges_exclude}) AS merges_exclude, toBool({inserts_exclude}) AS inserts_exclude, \
                 {builds} AS builds, {clears} AS clears, {bytes} AS bytes, {partitions} AS partitions"
            ))
            .bind(&self.collect)
            .fetch_one()
            .await
            .map_err(ch_error("read the state of the text index"))
    }

    /// Takes the index out: no build runs, no merge and no insert of collect writes it, and its data is cleared in the
    /// background. An insert that began before it can leave a part with the index: the next call clears it.
    pub async fn off(&self) -> Result<Reading, Error> {
        let r = self.read().await?;
        if r.builds > 0 {
            self.end().await?;
        }
        if !r.merges_exclude {
            self.run(&format!(
                "ALTER TABLE events MODIFY SETTING {ON_MERGE} = 'content_text'"
            ))
            .await?;
        }
        if !r.inserts_exclude {
            self.exclude_inserts().await?;
        }
        if r.bytes > 0 && r.clears == 0 {
            // The engine waits by default until every part is cleared, so also for the merges that run.
            self.store
                .clickhouse()
                .query("ALTER TABLE events CLEAR INDEX content_text")
                .with_setting("alter_sync", "0")
                .execute()
                .await
                .map_err(ch_error("clear the text index"))?;
        }
        if r.is_off() {
            return Ok(r);
        }
        self.read().await
    }

    /// Lets the merges build the index. `building` until `build` has run over the partitions; with none, the index is
    /// `ready` at once.
    pub async fn on(&self) -> Result<Reading, Error> {
        let r = self.read().await?;
        if r.merges_exclude {
            if !r.inserts_exclude {
                self.exclude_inserts().await?;
            }
            self.run(&format!("ALTER TABLE events RESET SETTING {ON_MERGE}"))
                .await?;
        } else if r.state() == SearchSurface::Ready {
            return Ok(r);
        }
        if r.partitions == 0 {
            self.built().await?;
        }
        self.read().await
    }

    /// The first insert into `events`, merge of it or build of the index that failed on memory since `since`, and in the
    /// last 10 minutes: the engine writes the inserts into `query_log`, the others into `part_log`. The text of an insert
    /// says where it writes: `tables` also has what it reads, and a statistics job reads `events` and cuts its slice when
    /// that fails on memory; and `tables` is empty for an insert that failed before its first block.
    pub async fn failed(&self, since: SystemTime) -> Result<Option<TextIndexStop>, Error> {
        // The logs are written some seconds late, and a new server has no table of a log before its first flush.
        self.run("SYSTEM FLUSH LOGS query_log, part_log").await?;
        let from = since.max(SystemTime::now() - LOOK_BACK);
        let from = from.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let window = format!("event_date >= toDate({from}) AND event_time >= toDateTime({from})");
        let first: Option<(String, i64)> = self
            .store
            .clickhouse()
            .query(&format!(
                "SELECT step, at * 1000 FROM (\
                 SELECT if(event_type = 'MergeParts', 'merge', 'build') AS step, \
                 toInt64(toUnixTimestamp(event_time)) AS at FROM system.part_log \
                 WHERE {window} AND database = currentDatabase() AND table = 'events' \
                 AND event_type IN ('MergeParts', 'MutatePart') AND error = {OUT_OF_MEMORY} \
                 UNION ALL \
                 SELECT 'insert', toInt64(toUnixTimestamp(event_time)) FROM system.query_log \
                 WHERE {window} AND type IN ('ExceptionBeforeStart', 'ExceptionWhileProcessing') \
                 AND query_kind = 'Insert' AND exception_code = {OUT_OF_MEMORY} \
                 AND current_database = currentDatabase() \
                 AND match(replaceAll(query, '`', ''), '^INSERT INTO events[ (]')\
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

    /// The partitions of `events` after the partition `done`, in the order of the build, each with its rows, and the
    /// rows of all.
    pub async fn left(&self, done: Option<&str>) -> Result<(Vec<(String, u64)>, u64), Error> {
        let all: Vec<(String, u64)> = self
            .store
            .clickhouse()
            .query(
                "SELECT partition_id, sum(rows) FROM system.parts \
                 WHERE database = currentDatabase() AND table = 'events' AND active \
                 GROUP BY partition_id ORDER BY partition_id",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the partitions of the text index"))?;
        let rows = all.iter().map(|(_, rows)| rows).sum();
        let left = all
            .into_iter()
            .filter(|(id, _)| done.is_none_or(|d| id.as_str() > d));
        Ok((left.collect(), rows))
    }

    /// Builds the index in the parts of the partition `id` that lack it, and waits for the end. One build runs at a
    /// time: the memory of two is that of both. So a build that an earlier maintain started ends first. So does a clear:
    /// the engine takes a build behind it into the same mutation of a part, which then has no index.
    pub async fn build(&self, id: &str) -> Result<(), Error> {
        loop {
            let r = self.read().await?;
            if r.builds == 0 && r.clears == 0 {
                break;
            }
            tokio::time::sleep(WAIT).await;
        }
        self.store
            .clickhouse()
            .query("ALTER TABLE events MATERIALIZE INDEX content_text IN PARTITION ID ?")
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

    async fn exclude_inserts(&self) -> Result<(), Error> {
        self.alter_collect(&format!("MODIFY SETTINGS {ON_INSERT} = 'content_text'"))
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

/// The text that the index of an archive reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, clickhouse::Row)]
pub struct Content {
    /// The bytes of the column `content`, compressed.
    pub compressed: u64,
    /// Those of the part of `events` with the most text, uncompressed.
    pub largest: u64,
}

/// `None` while no part of `events` gives the size of its text: ClickHouse has none for a compact part, below 10 MB.
pub async fn content(store: &Store) -> Result<Option<Content>, Error> {
    let content: Content = store
        .clickhouse()
        .query(
            "SELECT sum(column_data_compressed_bytes) AS compressed, max(column_data_uncompressed_bytes) AS largest \
             FROM system.parts_columns \
             WHERE database = currentDatabase() AND table = 'events' AND active AND column = 'content'",
        )
        .fetch_one()
        .await
        .map_err(ch_error("read the text of the archive"))?;
    Ok(Some(content).filter(|c| c.largest > 0))
}
