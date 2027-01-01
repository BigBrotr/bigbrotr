//! Act C: what the rule in force does not keep leaves the record. An old month goes as a partition, a kind by its rows, and
//! a text is taken out of its event. Nothing remembers how far it came: each step asks the record what does not fit, so a
//! kill costs the step that ran, and every step can be done twice.
//!
//! The copies of an event go before the event: without it nobody can name them any more.

use std::time::SystemTime;

use bigbrotr_core::keep::Rule;
use bigbrotr_core::policy::STANDING;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{Kind, KindRuns, Level, Window};

use crate::disk::{self, DiskFreeMin, PartitionSize};
use crate::door::{self, NotRead};
use crate::ops::bulk::Ids;
use crate::partition::OF_STANDING;
use crate::pg::Again;
use crate::pg::rows::keep_rule;
use crate::upkeep::{Turn, Waits};
use crate::{Error, Store, ch_error};

/// The tables that lead to an event, each with its column of the start of an id and the bytes of it. Each has the kind, the
/// time and `pk4` of the event too, and no partition by month.
pub(crate) const INDEXES: [(&str, &str, u8); 3] = [
    ("ids", "id8", 8),
    ("lists", "id4", 4),
    ("by_arrival", "id8", 8),
];
/// The tables of a month, the copies first.
const RECORD: [&str; 2] = ["copy_changes", "events"];
/// The kind of the query ids of these statements, by which `bulk::cancel` finds them.
const KIND: &str = "fit";
const NO_DROP_LIMIT: &str = "SETTINGS max_partition_size_to_drop = 0, max_table_size_to_drop = 0";

/// What a rule does not keep, as conditions on a row with `kind` and `created_at`. `None`: it keeps all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Misfit {
    /// Of the rows that go whole. Of `events`, of a copy and of an index the same.
    pub gone: Option<String>,
    /// Of the rows of `events` whose text goes; it reads `content_len` too, and never the text.
    pub bare: Option<String>,
}

impl Misfit {
    /// The same answer as `Rule::stored` gives for one event, but for what a person removed by name.
    pub fn of(rule: &Rule) -> Misfit {
        let ages = format!(
            "kind NOT IN ({})",
            STANDING.map(|k| k.0.to_string()).join(", ")
        );
        let old = |from: u64| (from > 0).then(|| format!("({ages} AND created_at < {from})"));
        let (mut gone, mut bare, mut long) = (Vec::new(), Vec::new(), Vec::new());
        let policy = rule.kinds();
        for kind in (0..=u16::MAX).map(Kind) {
            let level = policy.level(kind);
            let run = match level {
                Level::Skip => &mut gone,
                Level::Lean | Level::Meta => &mut bare,
                Level::Full => match policy.content_max(kind) {
                    Some(most) => {
                        extend(&mut long, kind.0, most);
                        continue;
                    }
                    None => continue,
                },
            };
            extend(run, kind.0, 0);
        }
        let kinds = |runs: Vec<Run>| runs.into_iter().map(|run| run.sql());
        let any = |parts: Vec<String>| (!parts.is_empty()).then(|| parts.join(" OR "));
        let long = long
            .into_iter()
            .map(|run| format!("({} AND content_len > {})", run.sql(), run.most));
        let gone = old(rule.events_from())
            .into_iter()
            .chain(kinds(gone))
            .collect();
        let bare = old(rule.text_from())
            .into_iter()
            .chain(kinds(bare))
            .chain(long)
            .collect();
        let gone = any(gone);
        // An event that goes needs no text taken out of it first.
        let stays = (gone.as_ref()).map_or_else(String::new, |gone| format!(" AND NOT ({gone})"));
        Misfit {
            bare: any(bare).map(|bare| format!("content_len > 0{stays} AND ({bare})")),
            gone,
        }
    }
}

/// The kinds from `first` to `last`, whose text is at most `most` bytes.
struct Run {
    first: u16,
    last: u16,
    most: u32,
}

impl Run {
    fn sql(&self) -> String {
        match self.first == self.last {
            true => format!("kind = {}", self.first),
            false => format!("kind BETWEEN {} AND {}", self.first, self.last),
        }
    }
}

fn extend(runs: &mut Vec<Run>, kind: u16, most: u32) {
    match runs.last_mut() {
        Some(run) if run.most == most && run.last.checked_add(1) == Some(kind) => run.last = kind,
        _ => runs.push(Run {
            first: kind,
            last: kind,
            most,
        }),
    }
}

/// One step that brings the record to `rule`, as `version` has it, at `now`: `More` after each month. What came in on the
/// insert day `lacks` or later stays for now, as the counts do not hold it yet and nobody can count it once it is gone;
/// `u16::MAX`: the disk is short, and nothing waits for them.
pub async fn step(
    store: &Store,
    (rule, version): (&Rule, i64),
    lacks: u16,
    min: DiskFreeMin,
    now: SystemTime,
) -> Result<Turn, Error> {
    // One of a worker that was killed goes on in the engine, and may be of an older rule.
    end(store).await?;
    let partitions = disk::partitions(store).await?;
    let mut waits = false;
    for month in old_months(rule, &partitions) {
        let of = month.value();
        let newest = newest(store, &format!("_partition_id = '{of}'")).await?;
        if newest.iter().any(|(_, day)| *day >= lacks) {
            waits = true;
            continue;
        }
        if !goes(store, (rule, version), now).await? {
            return Ok(Turn::More);
        }
        for table in RECORD {
            let sql = format!("ALTER TABLE {table} DROP PARTITION ID '{of}' {NO_DROP_LIMIT}");
            run(store, &sql, "drop a month that is not kept").await?;
        }
        return Ok(Turn::More);
    }
    let misfit = Misfit::of(rule);
    if let Some(gone) = &misfit.gone {
        let has = newest(store, gone).await?;
        if let Some((month, _)) = has.iter().find(|(_, day)| *day < lacks) {
            if !goes(store, (rule, version), now).await? {
                return Ok(Turn::More);
            }
            for table in RECORD {
                delete(store, table, Some(month), gone).await?;
            }
            return Ok(Turn::More);
        }
        waits |= !has.is_empty();
        // A row of an index goes after every event that gives it.
        for (index, ..) in INDEXES {
            if !waits && first(store, index, gone).await?.is_some() {
                delete(store, index, None, gone).await?;
                return Ok(Turn::More);
            }
        }
    }
    if !waits {
        store
            .postgres_run(Again::Always, keep_rule::has_taken)
            .await?;
    }
    if let Some(bare) = &misfit.bare {
        match take_text(store, bare, &partitions, min).await? {
            Turn::Done => {}
            turn => return Ok(turn),
        }
    }
    Ok(match waits {
        true => Turn::Waits(Waits::Counts),
        false => Turn::Done,
    })
}

/// Whether some of what `rule` takes came in on the insert day `lacks` or later, and so stays until it is counted (`step`).
pub async fn waits(store: &Store, rule: &Rule, lacks: u16) -> Result<bool, Error> {
    let months = old_months(rule, &disk::partitions(store).await?);
    let months = months
        .iter()
        .map(|m| format!("_partition_id = '{}'", m.value()));
    for taken in months.chain(Misfit::of(rule).gone) {
        let newest = newest(store, &taken).await?;
        if newest.iter().any(|(_, day)| *day >= lacks) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The months that `rule` takes whole and that have rows in a table of the record, the oldest first.
fn old_months(rule: &Rule, partitions: &[PartitionSize]) -> Vec<Partition> {
    let of_record = partitions
        .iter()
        .filter(|p| RECORD.contains(&p.table.as_str()));
    let months = of_record.filter_map(|p| {
        let value: u32 = p.partition.parse().ok()?;
        Partition::new(value).filter(|_| value != OF_STANDING)
    });
    let mut goes: Vec<Partition> = months.filter(|month| rule.takes_month(*month)).collect();
    goes.sort_by_key(|month| month.start());
    goes.dedup();
    goes
}

/// Before events go by the rule of `version`: what was read until `now` of the times and kinds that lose one counts no more,
/// so with a wider rule history reads there again, and the counts know that they have it. Before the first one it queues
/// what is made of the versions that go, and says that the rule takes some. `false`: another rule is in force by now, and
/// nothing may go by this one.
async fn goes(
    store: &Store,
    (rule, version): (&Rule, i64),
    now: SystemTime,
) -> Result<bool, Error> {
    let until = |t_to| Window { t_from: 0, t_to };
    let aging = KindRuns::all().without(&STANDING.into_iter().collect());
    let skipped = KindRuns::all().without(&KindRuns::all().within(rule.kinds().kept()));
    let mut lost = Vec::new();
    for (time, kinds) in [
        (until(rule.events_from()), aging),
        (until(u64::MAX), skipped),
    ] {
        if takes(store, time, &kinds).await? {
            lost.push(NotRead::by_rule(time, kinds, now));
        }
    }
    door::not_read(store, &lost).await?;
    if door::is_taking(store, version).await? {
        return Ok(true);
    }
    door::lists_again(store).await?;
    door::rule_takes(store, version).await
}

/// Whether the record has a row of `kinds` in `time`.
async fn takes(store: &Store, time: Window, kinds: &KindRuns) -> Result<bool, Error> {
    if time.is_empty() || kinds.is_empty() {
        return Ok(false);
    }
    let kinds: Vec<String> = (kinds.runs().iter())
        .map(|[a, b]| format!("kind BETWEEN {a} AND {b}"))
        .collect();
    let of = format!(
        "created_at >= {} AND created_at < {} AND ({})",
        time.t_from,
        time.t_to,
        kinds.join(" OR ")
    );
    for table in RECORD {
        if first(store, table, &of).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The partition of a row of `table` that `misfit` names.
pub(crate) async fn first(
    store: &Store,
    table: &str,
    misfit: &str,
) -> Result<Option<String>, Error> {
    let sql = format!("SELECT _partition_id FROM {table} WHERE {misfit} LIMIT 1");
    let found = store
        .clickhouse()
        .query(&sql)
        .fetch_optional::<String>()
        .await;
    found.map_err(ch_error(format!(
        "look for rows of {table} that are not kept"
    )))
}

/// The partitions of `events` with rows that `misfit` names, each with the newest insert day of them.
async fn newest(store: &Store, misfit: &str) -> Result<Vec<(String, u16)>, Error> {
    let sql = format!(
        "SELECT _partition_id, max(insert_day) FROM events WHERE {misfit} GROUP BY _partition_id ORDER BY _partition_id"
    );
    let rows = store.clickhouse().query(&sql).fetch_all().await;
    rows.map_err(ch_error("look for events that are not kept"))
}

/// Marks the rows as deleted: the engine writes a small file beside each part, and no reader sees them any more.
pub(crate) async fn delete(
    store: &Store,
    table: &str,
    partition: Option<&str>,
    misfit: &str,
) -> Result<(), Error> {
    let of = partition.map_or_else(String::new, |id| format!(" IN PARTITION ID '{id}'"));
    let sql = format!("DELETE FROM {table}{of} WHERE {misfit}");
    run(store, &sql, "delete rows that are not kept").await
}

/// Takes the text out of the smallest month that has one too many: it is written again, so it needs its own size free.
async fn take_text(
    store: &Store,
    bare: &str,
    partitions: &[PartitionSize],
    min: DiskFreeMin,
) -> Result<Turn, Error> {
    let sql = format!("SELECT DISTINCT _partition_id FROM events WHERE content != '' AND {bare}");
    let has: Vec<String> = store
        .clickhouse()
        .query(&sql)
        .fetch_all()
        .await
        .map_err(ch_error("look for texts that are not kept"))?;
    let months = partitions
        .iter()
        .filter(|p| p.table == "events" && has.contains(&p.partition));
    let Some(month) = months.min_by_key(|p| p.bytes) else {
        return Ok(Turn::Done);
    };
    if let Some(missing) = disk::missing(store, min, month.bytes).await? {
        return Ok(Turn::Waits(Waits::Room(missing)));
    }
    let sql = format!(
        "ALTER TABLE events UPDATE content = '' IN PARTITION ID '{}' WHERE content != '' AND {bare}",
        month.partition
    );
    run(
        store,
        &sql,
        "take the texts that are not kept out of a month",
    )
    .await?;
    Ok(Turn::More)
}

/// Runs a statement of the act to its end in the engine.
async fn run(store: &Store, sql: &str, at: &str) -> Result<(), Error> {
    let ids = Ids::of(store.clickhouse()).await?;
    let query = ids.tag(store.clickhouse().query_raw(sql), KIND);
    let query = query
        .with_setting("mutations_sync", "1")
        .with_setting("lightweight_deletes_sync", "1");
    query.execute().await.map_err(ch_error(at))
}

/// Ends what a killed worker left in the engine, which goes on with it. What it had done stays done.
pub async fn end(store: &Store) -> Result<(), Error> {
    let sql = "KILL MUTATION WHERE database = currentDatabase() AND NOT is_done \
               AND match(command, 'UPDATE (content|_row_exists) = ') SYNC";
    let ended = store.clickhouse().query_raw(sql).execute().await;
    ended.map_err(ch_error("end what a stopped worker began"))
}

/// One step that frees the disk of the rows that are marked as deleted: of the smallest partition with such rows, which is
/// written again without them. `Done`: none is left.
pub async fn free(store: &Store, min: DiskFreeMin) -> Result<Turn, Error> {
    let sql = "SELECT table, partition_id, sum(bytes_on_disk) AS bytes FROM system.parts \
               WHERE database = currentDatabase() AND active AND has(?, table) \
               GROUP BY table, partition_id HAVING max(has_lightweight_delete) = 1 ORDER BY bytes LIMIT 1";
    let tables = [&RECORD[..], &INDEXES.map(|(index, ..)| index)].concat();
    let found: Option<(String, String, u64)> = store
        .clickhouse()
        .query(sql)
        .bind(tables)
        .fetch_optional()
        .await
        .map_err(ch_error("look for deleted rows on the disk"))?;
    let Some((table, partition, bytes)) = found else {
        return Ok(Turn::Done);
    };
    if let Some(missing) = disk::missing(store, min, bytes).await? {
        return Ok(Turn::Waits(Waits::Room(missing)));
    }
    let sql = format!("ALTER TABLE {table} APPLY DELETED MASK IN PARTITION ID '{partition}'");
    run(store, &sql, "free the disk of deleted rows").await?;
    Ok(Turn::More)
}

#[cfg(test)]
pub(super) mod tests;
