//! What a damaged backup costs a restore (docs/spec/deploy.md#damaged-backup). A partition that is damaged costs that
//! partition: the newest older piece of it that passes stands in its place, else it stays empty, and the record says
//! nothing of it any more that it cannot prove (`settle`). A table with one partition has no such way: the restore stops
//! (`hopeless`).

use std::collections::BTreeSet;

use bigbrotr_core::policy::STANDING;
use bigbrotr_core::reading::Reason;
use bigbrotr_core::time::Partition;
use bigbrotr_core::{Kind, KindRuns, clock};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::super::backup::manifest::{Manifest, TableEntry};
use super::super::backup::piece::Pieces;
use super::super::backup::proof;
use super::super::backup::target::Target;
use super::super::backup::verify::NO_DROP_LIMIT;
use super::super::must_have_copy;
use super::super::prune::kept;
use super::command;
use crate::client::Client;
use crate::partition::{self, OF_STANDING, only};
use crate::pg::rows::backup_proof::{self, Outcome, Proof};
use crate::{Error, Store, ch_error, pg_error};

/// The partition of a table with no `PARTITION BY`.
pub(crate) const WHOLE: &str = "all";

/// The tables with the partitions of `events` that name an event: a row of them without its body would say of an event
/// that it is here.
const OF_AN_EVENT: [&str; 2] = ["copy_changes", "prune_kept"];

/// One part of the record that the backup does not give back as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Damaged {
    pub table: String,
    /// The name of the partition, as the manifest has it.
    pub partition: String,
    /// The partition in words: `March 2026`, `before 2020`, `kinds 0, 3, 5, 62 and 10002`.
    pub name: String,
    /// What the target lacks, or the step that failed: `file`, `restore`, `count`, `checksum`, with what it found.
    pub detail: String,
    /// The older backup whose piece stands in its place; null when no older one is good: the part is empty.
    pub instead: Option<String>,
}

/// A partition in words.
pub(crate) fn words(partition: &str) -> String {
    match partition.parse() {
        Ok(p) => partition::words(p),
        Err(_) => partition.to_owned(),
    }
}

impl Damaged {
    pub(super) fn of(e: &TableEntry, detail: String, instead: Option<&Manifest>) -> Damaged {
        Damaged {
            table: e.table.clone(),
            partition: e.partition.clone(),
            name: words(&e.partition),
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
/// 1. a partition whose tables come from two backups holds what a prune between the two left: an event of an older piece with
///    no copy in the newer ones is a removed one, and goes again;
/// 2. no row names an event whose body is gone, and no journal of a cut epoch brings such a copy back at the next
///    start of collect;
/// 3. an event that lost its copies stays, named in `prune_kept`: a relay may have deleted it since;
/// 4. the partition proves nothing: no reading holds a second of a month, or asked a kind of `STANDING`, so an answer says
///    "unknown", never "absent", and collect reads it again from each relay (`forget`);
/// 5. the proof of each damaged piece failed, so the next backup copies that partition whole.
pub(super) async fn settle(
    store: &Store,
    pg: &tokio_postgres::Client,
    m: &Manifest,
    damaged: &[Damaged],
) -> Result<(), Error> {
    let partitions = |tables: &[&str]| -> BTreeSet<u32> {
        let of = damaged
            .iter()
            .filter(|d| tables.contains(&d.table.as_str()));
        of.filter_map(|d| d.partition.parse().ok()).collect()
    };
    let (bodies, copies) = (partitions(&["events"]), partitions(&OF_AN_EVENT));
    for &p in bodies.difference(&copies) {
        remove_without_copy(store, p).await?;
    }
    for &p in bodies.union(&copies) {
        for table in OF_AN_EVENT {
            remove_without_body(store, table, p).await?;
        }
    }
    if !bodies.is_empty() {
        pg.batch_execute("DELETE FROM epoch_journal")
            .await
            .map_err(pg_error("empty the journal of the cut epochs"))?;
    }
    for p in copies {
        name_without_copy(store, p).await?;
    }
    for p in partitions(&["events", "copy_changes"]) {
        forget(store, p).await?;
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
            proven_at: clock::now(),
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

/// The rows of the partition `p` in pieces whose keys fit in memory, as filters of a table that has the partitions of
/// `events`: a day of a month; a month of the one that has all times; the two that are no month hold few rows, as one.
fn pieces(p: u32) -> Vec<String> {
    const DAY: u64 = 86_400;
    let of_time = |(first, last): (u64, u64)| {
        format!("{} AND created_at BETWEEN {first} AND {last}", only(p))
    };
    if p == OF_STANDING {
        let months = Partition::all().map(|month| of_time(month.seconds().into_inner()));
        return months.collect();
    }
    match partition::month(p) {
        None => vec![only(p)],
        Some(month) => (month.start_s()..month.next().start_s())
            .step_by(86_400)
            .map(|day| of_time((day, day + DAY - 1)))
            .collect(),
    }
}

/// Deletes the rows of `table` in the partition `p` whose event has no body, a piece at a time; the whole partition when
/// it has no event.
async fn remove_without_body(store: &Store, table: &str, p: u32) -> Result<(), Error> {
    let ch = store.clickhouse();
    let event: Option<u8> = ch
        .query(&format!("SELECT 1 FROM events WHERE {} LIMIT 1", only(p)))
        .fetch_optional()
        .await
        .map_err(ch_error("look for an event of the partition"))?;
    if event.is_none() {
        return empty(ch, table, &p.to_string()).await;
    }
    for piece in pieces(p) {
        let gone = format!(
            "{piece} AND (created_at, id) NOT IN (SELECT created_at, id FROM events WHERE {piece})"
        );
        delete(ch, table, p, &gone).await?;
    }
    Ok(())
}

/// Deletes the events of the partition `p` that have no copy and no other reason for it, a piece at a time.
async fn remove_without_copy(store: &Store, p: u32) -> Result<(), Error> {
    for piece in pieces(p) {
        delete(store.clickhouse(), "events", p, &without_copy(&piece)).await?;
    }
    Ok(())
}

/// Deletes the rows `gone` of the partition `p` of `table`; no row, no statement that writes.
async fn delete(ch: &Client, table: &str, p: u32, gone: &str) -> Result<(), Error> {
    let at = || {
        ch_error(format!(
            "remove the rows of {table} that the partition lost"
        ))
    };
    let row: Option<u8> = ch
        .query(&format!("SELECT 1 FROM {table} WHERE {gone} LIMIT 1"))
        .fetch_optional()
        .await
        .map_err(at())?;
    if row.is_some() {
        let sql = format!("DELETE FROM {table} IN PARTITION ID '{p}' WHERE {gone}");
        ch.query(&sql).execute().await.map_err(at())?;
    }
    Ok(())
}

/// The events of `piece` that have no copy and no other reason for it (docs/spec/data.md#prune-kept), as a filter of
/// `events`.
fn without_copy(piece: &str) -> String {
    format!(
        "{piece} AND {} AND {} AND (created_at, id) NOT IN (SELECT created_at, id FROM copy_changes WHERE {piece})",
        must_have_copy(),
        kept::unnamed(piece)
    )
}

/// Drops one partition of a table, whatever its size (docs/spec/data.md#drop-limits).
pub(crate) async fn empty(ch: &Client, table: &str, partition: &str) -> Result<(), Error> {
    ch.query(&format!(
        "ALTER TABLE {table} DROP PARTITION ID '{partition}' {NO_DROP_LIMIT}"
    ))
    .execute()
    .await
    .map_err(ch_error(format!("empty {table}/{partition}")))
}

/// Names in `prune_kept` the events of the partition `p` that have no copy now.
async fn name_without_copy(store: &Store, p: u32) -> Result<(), Error> {
    for piece in pieces(p) {
        let sql = format!(
            "INSERT INTO prune_kept (part, insert_day, created_at, id) \
             SELECT DISTINCT {p}, insert_day, created_at, id FROM events WHERE {}",
            without_copy(&piece)
        );
        let named = store.clickhouse().query(&sql).execute().await;
        named.map_err(ch_error("name the events that lost their copies"))?;
    }
    Ok(())
}

/// Takes the partition `p` out of what the readings looked at, so less is claimed than was read, never more. A second run
/// finds nothing to do, or the same rows.
async fn forget(store: &Store, p: u32) -> Result<(), Error> {
    let statements = match Partition::new(p) {
        Some(month) => forgetting(month).to_vec(),
        None => forgetting_kinds().to_vec(),
    };
    for sql in statements {
        let done = store.clickhouse().query(&sql).execute().await;
        done.map_err(ch_error("take the damaged partition out of the readings"))?;
    }
    Ok(())
}

/// The statements of `forget` for the partition of `STANDING`: no reading asked these kinds, and of the others each one
/// says what it said. One that asked no other kind goes.
fn forgetting_kinds() -> [String; 2] {
    let others = (0..=u16::MAX).map(Kind).filter(|k| !STANDING.contains(k));
    let others: KindRuns = others.collect();
    let others: Vec<(u16, u16)> = others.runs().iter().map(|&[a, b]| (a, b)).collect();
    let kinds = format!(
        "arrayFilter(run -> run.1 <= run.2, arrayFlatten(arrayMap( \
           asked -> arrayMap(other -> (greatest(asked.1, other.1), least(asked.2, other.2)), {others:?}), kinds)))"
    );
    let asked = STANDING.map(|k| format!("(run.1 <= {0} AND run.2 >= {0})", k.0));
    let asked = format!("arrayExists(run -> {}, kinds)", asked.join(" OR "));
    [
        format!(
            "ALTER TABLE readings DELETE WHERE {asked} AND empty({kinds}) SETTINGS mutations_sync = 2"
        ),
        format!(
            "ALTER TABLE readings UPDATE kinds = CAST({kinds}, 'Array(Tuple(UInt16, UInt16))') WHERE {asked} \
             SETTINGS mutations_sync = 2"
        ),
    ]
}

/// The statements of `forget` for a month, or for the time before the first or after the last one: a time that no reading
/// holds is due by itself. A reading of the past keeps the part above the month, or the one below it when it has none
/// above; one of live is parted around it. After a stop behind any of them, all of them again end in the same rows.
fn forgetting(month: Partition) -> [String; 4] {
    // The last second that a `DateTime64(3)` holds; the last partition has no end.
    const LAST: u64 = 10_413_791_999;
    let (from, last) = month.seconds().into_inner();
    let to = last.saturating_add(1);
    let instant = |s: u64| format!("fromUnixTimestamp64Milli({}, 'UTC')", s.min(LAST) * 1_000);
    let (from_at, to_at) = (instant(from), instant(to));
    let lost = Reason::Lost.word();
    let live = format!("looks_at = 'live' AND started_at < {to_at} AND ended_at > {from_at}");
    // The rows of one reading, not merged yet, must agree on `created_to`, so it follows from the time that was asked alone.
    let is_below = format!("(created_from < {from} AND created_to <= {to})");
    [
        format!(
            "ALTER TABLE readings UPDATE \
               read_back_to = multiIf({is_below}, least(read_back_to, {from}), created_to > {to}, {to}, created_to), \
               created_to = if({is_below}, {from}, created_to), \
               reason = if(NOT {is_below} AND outcome = 'complete', '{lost}', toString(reason)), \
               outcome = if(NOT {is_below} AND outcome = 'complete', 'interrupted', toString(outcome)) \
             WHERE looks_at = 'past' AND created_from < {to} AND created_to > {from} AND (created_to <= {to} OR read_back_to < {to}) \
             SETTINGS mutations_sync = 2"
        ),
        // A row of an earlier moment, not merged yet, would stand again once the last row of its reading goes.
        format!(
            "ALTER TABLE readings DELETE WHERE looks_at = 'live' AND ended_at <= {from_at} \
               AND (relay_url_id, started_at) IN (SELECT relay_url_id, started_at FROM readings WHERE {live}) \
             SETTINGS mutations_sync = 2"
        ),
        // The part below the month starts a millisecond late: with the key of the whole reading, which ended later, a
        // merge before the DELETE would keep the whole one alone. What was counted stays with the first part.
        format!(
            "INSERT INTO readings SELECT * EXCEPT (part) REPLACE ( \
               part.1 AS started_at, part.2 AS ended_at, \
               if(part.3 = 'below', 'interrupted', toString(outcome)) AS outcome, \
               if(part.3 = 'below', '{lost}', toString(reason)) AS reason, \
               if(part.3 = 'rest', 0, events_received) AS events_received, if(part.3 = 'rest', 0, bytes_received) AS bytes_received, \
               if(part.3 = 'rest', mapFilter((k, v) -> 0, events_rejected), events_rejected) AS events_rejected) \
             FROM (SELECT *, arrayJoin(arrayFilter(p -> p.1 < p.2, [ \
                     (started_at + toIntervalMillisecond(1), {from_at}, 'below'), \
                     ({to_at}, ended_at, if(started_at + toIntervalMillisecond(1) < {from_at}, 'rest', 'above'))])) AS part \
                   FROM readings FINAL WHERE {live})"
        ),
        format!("ALTER TABLE readings DELETE WHERE {live} SETTINGS mutations_sync = 2"),
    ]
}

#[cfg(test)]
mod tests;
