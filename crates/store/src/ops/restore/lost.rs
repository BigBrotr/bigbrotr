//! What a damaged backup costs a restore (docs/spec/deploy.md#damaged-backup). A month that is damaged costs
//! that month: the newest older piece of it that passes stands in its place, else it stays empty, and the record says
//! nothing of it any more that it cannot prove (`settle`). A table with no month has no such way: the restore stops
//! (`hopeless`).

use std::collections::BTreeSet;
use std::time::SystemTime;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::super::backup::manifest::{Manifest, TableEntry};
use super::super::backup::piece::Pieces;
use super::super::backup::proof;
use super::super::backup::target::Target;
use super::super::backup::verify::NO_DROP_LIMIT;
use super::super::prune::kept;
use super::super::sighted;
use super::command;
use crate::calendar::{BEFORE_2020, FROM_2040, partition_bounds, partition_words};
use crate::pg::rows::backup_proof::{self, Outcome, Proof};
use crate::{Error, Store, ch_error, pg_error};

/// The partition of a table with no `PARTITION BY`.
pub(crate) const WHOLE: &str = "all";

/// The tables whose partition is a run of the ranking, not a month.
const OF_A_RUN: [&str; 2] = ["rank", "rank_edges"];

/// The tables whose partition is a month of `created_at` and that name an event: a row of them without its body would
/// say of an event that it is here.
const OF_AN_EVENT: [&str; 3] = ["transitions", "sightings", "prune_kept"];

/// One part of the record that the backup does not give back as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Damaged {
    pub table: String,
    /// The name of the partition, as the manifest has it.
    pub partition: String,
    /// The partition in words: `March 2026`, `before 2020`, `run 12`.
    pub name: String,
    /// What the target lacks, or the step that failed: `file`, `restore`, `count`, `checksum`, with what it found.
    pub detail: String,
    /// The older backup whose piece stands in its place; null when no older one is good: the part is empty.
    pub instead: Option<String>,
}

/// The partition of `e` in words.
pub(crate) fn words(table: &str, partition: &str) -> String {
    match partition.parse::<u32>() {
        Ok(run) if OF_A_RUN.contains(&table) => format!("run {run}"),
        Ok(value) => partition_words(value),
        Err(_) => partition.to_owned(),
    }
}

impl Damaged {
    pub(super) fn of(e: &TableEntry, detail: String, instead: Option<&Manifest>) -> Damaged {
        Damaged {
            table: e.table.clone(),
            partition: e.partition.clone(),
            name: words(&e.table, &e.partition),
            detail,
            instead: instead.map(|m| m.id.clone()),
        }
    }
}

/// The other pieces of the partition of `e` in the backups `all` before `m`, the newest first, each one once, whose
/// files are at the target: those that can stand in its place. One of other schema files cannot.
pub(super) fn older<'a>(
    all: &'a [Manifest],
    m: &Manifest,
    there: &Pieces,
    e: &TableEntry,
) -> Vec<(&'a Manifest, &'a TableEntry)> {
    let mut seen = BTreeSet::from([e.piece.as_str()]);
    let mut out = Vec::new();
    for other in before(all, m) {
        let same = |x: &&TableEntry| (&x.table, &x.partition) == (&e.table, &e.partition);
        if let Some(x) = other.tables.iter().find(same)
            && seen.insert(&x.piece)
            && there.missing(other, x).is_none()
        {
            out.push((other, x));
        }
    }
    out
}

/// The backups of `all`, newest last, before `m` that this build restores, the newest first.
fn before<'a>(all: &'a [Manifest], m: &Manifest) -> impl Iterator<Item = &'a Manifest> {
    let at = all.iter().position(|other| other.id == m.id).unwrap_or(0);
    all[..at]
        .iter()
        .rev()
        .filter(|other| other.same_schema_files().is_ok())
}

/// The refusal of the backup `m`, whose `what` has no month and is damaged as `detail` says: the record is no record
/// without it. It names the newest older backup that may be good: one whose tables with no month have all their files,
/// and whose piece of `table`, where a table failed, is another one.
pub(super) async fn hopeless(
    target: &Target,
    (all, there): (&[Manifest], &Pieces),
    (m, from): (&Manifest, Option<&str>),
    (table, detail): (&str, &str),
) -> Result<Error, Error> {
    let of = |m: &Manifest| {
        let mut whole = m.tables.iter().filter(|e| e.partition == WHOLE);
        whole.find(|e| e.table == table).map(|e| e.piece.clone())
    };
    let failed = of(m);
    let mut good = None;
    for other in before(all, m).collect::<Vec<_>>() {
        let piece = of(other);
        if (piece.is_none() || piece != failed)
            && missing_whole(target, other, there).await?.is_none()
        {
            good = Some(other);
            break;
        }
    }
    Ok(Error::RestoreRefused {
        reason: format!(
            "backup {} is damaged: {table}, a part that every restore needs, cannot be brought back ({detail}). Nothing \
             of the backup stays in the engines",
            m.id
        ),
        fix: match good {
            Some(good) => format!(
                "restore the newest older backup that may be good: {}",
                command(&good.id, from)
            ),
            None => "no older backup at the target may be good: with another copy of the target, restore from that one"
                .to_owned(),
        },
    })
}

/// The first part of `m` that has no month and lacks a file at the target, with what it lacks: a table of ClickHouse with
/// one partition, or a file of PostgreSQL.
pub(super) async fn missing_whole(
    target: &Target,
    m: &Manifest,
    there: &Pieces,
) -> Result<Option<(String, String)>, Error> {
    for e in m.tables.iter().filter(|e| e.partition == WHOLE) {
        if let Some(what) = there.missing(m, e) {
            return Ok(Some((e.table.clone(), what)));
        }
    }
    let files = target.files(&format!("backups/{}/postgres", m.id)).await?;
    Ok(m.postgres.iter().find_map(|f| {
        let what = f.missing(&m.path_of(f), &files)?;
        Some((proof::name(&format!("pg:{}", f.table), ""), what))
    }))
}

/// Makes the restored record say only what it can prove once the parts `damaged` of the backup `m` are replaced or empty,
/// before `reconcile` reads it:
///
/// 1. a month whose tables come from two backups holds what a prune between the two left: an event of an older piece with
///    no sighting in the newer ones is a removed one, and goes again;
/// 2. no row names an event whose body is gone, and no journal of a cut epoch brings such a sighting back at the next
///    start of collect;
/// 3. an event that lost its sightings stays, named in `prune_kept`: a relay may have deleted it since;
/// 4. the month proves nothing: no history session covers a second of it, so an answer says "unknown", never "not seen",
///    and collect asks each relay for it again (`ask_again`);
/// 5. a run of the ranking that lost a part is gone, and maintain computes the next one;
/// 6. the proof of each damaged piece failed, so the next backup copies that partition whole.
pub(super) async fn settle(
    store: &Store,
    pg: &tokio_postgres::Client,
    m: &Manifest,
    damaged: &[Damaged],
) -> Result<(), Error> {
    let months = |tables: &[&str]| -> BTreeSet<u32> {
        let of = damaged
            .iter()
            .filter(|d| tables.contains(&d.table.as_str()));
        of.filter_map(|d| d.partition.parse().ok()).collect()
    };
    let (bodies, unsighted) = (months(&["events"]), months(&["sightings", "prune_kept"]));
    for &month in bodies.difference(&unsighted) {
        without_sighting(store, month).await?;
    }
    for month in months(&["events"]).union(&months(&OF_AN_EVENT)) {
        for table in OF_AN_EVENT {
            without_body(store, table, *month).await?;
        }
    }
    if !bodies.is_empty() {
        pg.batch_execute("DELETE FROM epoch_journal")
            .await
            .map_err(pg_error("empty the journal of the cut epochs"))?;
    }
    for month in unsighted {
        name_unsighted(store, month).await?;
    }
    for month in months(&["events", "sightings"]) {
        ask_again(store, month).await?;
    }
    // An older piece of a run holds the whole run: its rows never change.
    let runs = damaged
        .iter()
        .filter(|d| OF_A_RUN.contains(&d.table.as_str()) && d.instead.is_none());
    for run in runs.filter_map(|d| d.partition.parse().ok()) {
        drop_run(store, run).await?;
    }
    for d in damaged {
        let piece = m
            .tables
            .iter()
            .find(|e| (&e.table, &e.partition) == (&d.table, &d.partition));
        let proof = Proof {
            tbl: d.table.clone(),
            partition: d.partition.clone(),
            backup: m.id.clone(),
            piece: piece.map_or_else(String::new, |e| e.piece.clone()),
            cycle: 0,
            proven_at: SystemTime::now(),
            result: Outcome::Fail,
            detail: Some(d.detail.clone()),
            record_bad: false,
            of_an_older: false,
            restored: None,
        };
        backup_proof::put(pg, &proof).await?;
    }
    Ok(())
}

/// The filters on `created_at` that part the partition `month` into pieces whose keys fit in memory: a day of a month; the
/// two that are no month hold few rows, as one.
fn days(month: u32) -> Vec<String> {
    const DAY: u64 = 86_400;
    let (from, to) = partition_bounds(month);
    let window = |from: u64, to: u64| format!("created_at >= {from} AND created_at < {to}");
    match month {
        BEFORE_2020 | FROM_2040 => vec![window(from, to)],
        _ => (0..(to - from) / DAY)
            .map(|day| window(from + day * DAY, from + (day + 1) * DAY))
            .collect(),
    }
}

/// Deletes the rows of `table` in the partition `month` whose event has no body, a day at a time; the whole partition when
/// the month has no event.
async fn without_body(store: &Store, table: &str, month: u32) -> Result<(), Error> {
    let ch = store.clickhouse();
    let event: Option<u8> = ch
        .query("SELECT 1 FROM events WHERE _partition_id = ? LIMIT 1")
        .bind(month.to_string())
        .fetch_optional()
        .await
        .map_err(ch_error("look for an event of the month"))?;
    if event.is_none() {
        return empty(ch, table, &month.to_string()).await;
    }
    for day in days(month) {
        let gone = format!(
            "{day} AND (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {day})"
        );
        delete(ch, table, month, &gone).await?;
    }
    Ok(())
}

/// Deletes the events of the partition `month` that have no sighting and no other reason for it, a day at a time.
async fn without_sighting(store: &Store, month: u32) -> Result<(), Error> {
    for day in days(month) {
        delete(store.clickhouse(), "events", month, &unsighted(&day)).await?;
    }
    Ok(())
}

/// Deletes the rows `gone` of the partition `month` of `table`; no row, no statement that writes.
async fn delete(ch: &clickhouse::Client, table: &str, month: u32, gone: &str) -> Result<(), Error> {
    let at = || ch_error(format!("remove the rows of {table} that the month lost"));
    let row: Option<u8> = ch
        .query(&format!("SELECT 1 FROM {table} WHERE {gone} LIMIT 1"))
        .fetch_optional()
        .await
        .map_err(at())?;
    if row.is_some() {
        let sql = format!("DELETE FROM {table} IN PARTITION ID '{month}' WHERE {gone}");
        ch.query(&sql).execute().await.map_err(at())?;
    }
    Ok(())
}

/// The events of `day`, a filter on `created_at`, that have no sighting and no other reason for it
/// (docs/spec/data.md#prune-kept), as a filter of `events`.
fn unsighted(day: &str) -> String {
    format!(
        "{day} AND {} AND {} AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings WHERE {day})",
        sighted(),
        kept::unnamed(day)
    )
}

/// Drops one partition of a table, whatever its size (docs/spec/data.md#drop-limits).
pub(super) async fn empty(
    ch: &clickhouse::Client,
    table: &str,
    partition: &str,
) -> Result<(), Error> {
    ch.query(&format!(
        "ALTER TABLE {table} DROP PARTITION ID '{partition}' {NO_DROP_LIMIT}"
    ))
    .execute()
    .await
    .map_err(ch_error(format!("empty {table}/{partition}")))
}

/// Names in `prune_kept` the events of the partition `month` that have no sighting now.
async fn name_unsighted(store: &Store, month: u32) -> Result<(), Error> {
    for day in days(month) {
        let sql = format!(
            "INSERT INTO prune_kept (ins, created_at, id) SELECT DISTINCT ins, created_at, id FROM events WHERE {}",
            unsighted(&day)
        );
        let named = store.clickhouse().query(&sql).execute().await;
        named.map_err(ch_error("name the events that lost their sightings"))?;
    }
    Ok(())
}

/// Takes the seconds of `month` out of each written window of a history session, and writes one session for each relay
/// that was collected in it or since: a live recovery that asked the month and got nothing, with the note `lost` in its
/// filter (docs/spec/data.md#sessions). History asks each second that no written window holds, below the top of its
/// range by itself, and above it only what a recovery asked (docs/spec/collect.md#recovery-windows), so both are needed. A window
/// that goes over both ends of the month keeps its part below it: no writer makes one, and less is asked again, never
/// claimed. The ids are above every id that is there, and `reconcile` moves the sequence above them.
async fn ask_again(store: &Store, month: u32) -> Result<(), Error> {
    let ch = store.clickhouse();
    let at = || ch_error("take the damaged month out of the coverage");
    let (from, to) = partition_bounds(month);
    ch.query(&format!(
        "ALTER TABLE sessions UPDATE t_from = if(t_from >= {from} AND t_to > {to}, {to}, t_from), \
           t_to = multiIf(t_from < {from}, {from}, t_to > {to}, t_to, t_from) \
         WHERE method IN ('req', 'neg') AND t_from < t_to AND t_from < {to} AND t_to > {from} \
         SETTINGS mutations_sync = 2"
    ))
    .execute()
    .await
    .map_err(at())?;
    // Up to the end of the record: live asks what came after it. So the row ends where the record ends too.
    ch.query(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         WITH (SELECT tuple(max(id), max(ended)) FROM sessions) AS last, \
           assumeNotNull(last.2) AS ends, least({to}, toUInt64(toUnixTimestamp(ends)) + 1) AS top \
         SELECT assumeNotNull(last.1) + row_number() OVER (ORDER BY relay), relay, 'anon', 'req', \
           concat('{{\"since\":{from},\"until\":', toString(top - 1), ',\"lost\":true}}'), top, top, \
           fromUnixTimestamp64Milli(toInt64(top - 1) * 1000), ends, 'interrupted' \
         FROM (SELECT DISTINCT relay FROM sessions WHERE status != 'open' AND toUnixTimestamp(ended) >= {from}) \
         WHERE top > {from}"
    ))
    .execute()
    .await
    .map_err(at())
}

/// Removes the run `run` of the ranking, which lost a part (docs/spec/statistics.md#rank).
async fn drop_run(store: &Store, run: u32) -> Result<(), Error> {
    let ch = store.clickhouse();
    ch.query("DELETE FROM rank_runs WHERE run = ?")
        .bind(run)
        .execute()
        .await
        .map_err(ch_error("remove the run of the ranking that lost a part"))?;
    for table in OF_A_RUN {
        empty(ch, table, &run.to_string()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{days, words};

    // Property: each second of a month is in one of its parts, and a run of the ranking is no month. Source of truth: the
    // days of March 2026 and its first and last second, by `date -u +%s`.
    #[test]
    fn a_month_in_days_and_words() {
        let parts = days(202603);
        assert_eq!(parts.len(), 31);
        assert_eq!(
            parts[0],
            "created_at >= 1772323200 AND created_at < 1772409600"
        );
        assert_eq!(
            parts[30],
            "created_at >= 1774915200 AND created_at < 1775001600"
        );
        assert_eq!(days(0), ["created_at >= 0 AND created_at < 1577836800"]);
        assert_eq!(days(1).len(), 1);
        assert_eq!(words("events", "202603"), "March 2026");
        assert_eq!(words("rank", "12"), "run 12");
        assert_eq!(words("samples", "x"), "x");
    }
}
