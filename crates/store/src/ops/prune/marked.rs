//! `prune --marked --to lean|meta` (docs/spec/data.md#marked-level): the level of the events that are deleted, expired
//! or vanished at the end of the last insert day that the table `deletion` has done. The plan counts them; step 1
//! writes their keys, once; step 2 writes the lowered row of each key, one partition at a time; the end marks the
//! partitions for the compaction. The old row loses at every read from then on, so nothing is deleted and collect is
//! not paused.

use bigbrotr_core::clock;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::keys::COLUMNS;
use super::room::Writes;
use super::{Copied, Form, Lock, Plan, Poorer, Stop, freed, keys, room};
use crate::calendar::date;
use crate::ops::{PER_PARTITION, bulk};
use crate::partition::only;
use crate::pg::rows::repeats::{self, Table};
use crate::pg::rows::{derived, job, own_events};
use crate::writer::{Lowering, REQUESTS};
use crate::{Error, Store, ch_error};

/// The rows of `deletion` that one statement of the selection holds in memory: 2 M took 0.3 GB. The authors of one first
/// byte can have more.
const MOST_REQUESTS: u64 = 2_000_000;

/// The share of the memory of a statement from which a join of the selection goes on over the disk, so no author decides
/// what it needs. It has three of them. Only a join can do that: an `IN` holds its whole set.
const JOIN_SHARE: &str = "0.2";

/// The keys that one statement of the copy holds in memory: 0.25 M took 0.07 GB. An author can mark each event of a month
/// with one request.
const MOST_KEYS: u64 = 250_000;

/// The marked events that `--marked` lowers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MarkedDoc {
    /// The last insert day whose marks count, `YYYY-MM-DD`; `null` before the first closed day.
    pub until: Option<String>,
    /// The events that their author asked to delete. An event with more than one reason counts once, by the first.
    pub deleted: u64,
    /// Of the others, those whose `expiration` passed.
    pub expired: u64,
    /// Of the others, those whose author asked every relay to forget them.
    pub vanished: u64,
    /// The bytes that maintain writes to compact the partitions: what they have on disk now.
    pub compaction_bytes: u64,
}

/// The `arg` of the row.
#[derive(Serialize, Deserialize)]
struct MarkedArg {
    marked: bool,
    to: String,
}

/// `{"marked":true,"to":"lean"}` (docs/spec/data.md#small-record).
pub(super) fn arg(to: Poorer) -> String {
    let arg = MarkedArg {
        marked: true,
        to: to.as_str().to_owned(),
    };
    serde_json::to_string(&arg).unwrap_or_default()
}

pub(super) fn parse(arg: &str) -> Option<Poorer> {
    let arg: MarkedArg = serde_json::from_str(arg).ok()?;
    Poorer::named(&arg.to).filter(|_| arg.marked)
}

/// What decides whether an event is marked, read once for each selection.
struct Marks {
    /// The last insert day that `deletion` has done.
    day: i32,
    /// The keys that signed an event of this installation: an operator does not take the own record out by a sweep.
    own: Vec<[u8; 32]>,
    /// The lowest and the highest first byte of the authors of each statement.
    slices: Vec<(u8, u8)>,
}

impl Marks {
    /// `None` before the first closed day: no mark is known. `Err(PruneIndexIncomplete)` while `deletion` waits for its
    /// rebuild.
    async fn read(store: &Store) -> Result<Option<Marks>, Error> {
        let pg = store.postgres();
        let Some(deletion) = derived::get(pg, "deletion").await? else {
            return Ok(None);
        };
        // First the state: a restore leaves the table empty and with no day, and a mark that is not there is no "nothing
        // to lower".
        let rebuild = job::states(pg, &["rebuild:deletion".to_owned()]).await?;
        if deletion.state != derived::State::Ok
            || rebuild.iter().any(|(_, state)| *state != job::State::Done)
        {
            return Err(Error::PruneIndexIncomplete {
                detail: "the table deletion, which has the requests, is not built again yet, so the marked events are \
                         not known; nothing was changed"
                    .to_owned(),
                fix: "bigbrotr rebuild deletion, if no rebuild of it runs; then the same prune".to_owned(),
                // the new table takes the place of the old one at its end
                progress: Some(0),
            });
        }
        if deletion.done_insert_day <= 0 {
            return Ok(None);
        }
        let requests: Vec<(u8, u64)> = bulk::limited(store.clickhouse())
            .query(
                "SELECT reinterpretAsUInt8(substring(author, 1, 1)) AS byte, count() FROM deletion \
                 GROUP BY byte ORDER BY byte",
            )
            .fetch_all()
            .await
            .map_err(ch_error("count the requests to delete"))?;
        let own = own_events::signers(pg).await?;
        Ok(Some(Marks {
            day: deletion.done_insert_day,
            own: own.iter().map(|signer| signer.pubkey).collect(),
            slices: slices(&requests, MOST_REQUESTS),
        }))
    }

    /// The marked events of the authors `slice` that are not lowered to `to` yet, each once with its key, its level and
    /// the first of its reasons. The marks are those of the view `bb.events`, at the end of the day `day`.
    fn select(&self, (lowest, highest): (u8, u8), to: Poorer) -> String {
        let authors = |column: &str| {
            format!(
                "{column} BETWEEN unhex('{lowest:02x}{}') AND unhex('{highest:02x}{}')",
                "00".repeat(31),
                "ff".repeat(31)
            )
        };
        let (author, mut pubkey) = (authors("author"), authors("pubkey"));
        if !self.own.is_empty() {
            let own: Vec<String> = self
                .own
                .iter()
                .map(|key| format!("unhex('{}')", hex::encode(key)))
                .collect();
            pubkey = format!("{pubkey} AND pubkey NOT IN ({})", own.join(", "));
        }
        format!(
            "SELECT e.part AS part, e.kind AS kind, e.pubkey AS pubkey, e.created_at AS created_at, e.id AS id, e.level AS level, \
               multiIf(n.is_named OR a.target != '' AND a.until >= e.created_at, 'deleted', e.is_expired, 'expired', \
                       v.is_asked AND v.until >= e.created_at, 'vanished', '') AS reason \
             FROM ( \
               SELECT toUInt32(_partition_id) AS part, kind, pubkey, created_at, id, level, \
                 if(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999, \
                    concat(toString(kind), ':', lower(hex(pubkey)), ':', \
                           if(kind >= 30000, arrayFirst(t -> t[1] = 'd', tags)[2], '')), '') AS coordinate, \
                 substring(id, 1, 32) AS target, \
                 arrayFirst(t -> t[1] = 'expiration', tags)[2] AS expiration, \
                 match(expiration, '^0*[1-9][0-9]{{0,18}}$') AND toUInt64OrZero(expiration) < {end} AS is_expired \
               FROM events FINAL \
               WHERE {pubkey} AND kind NOT IN {REQUESTS} AND insert_day <= {day} AND NOT (lowered = 1 AND level <= '{to}')) AS e \
             LEFT ANY JOIN (SELECT target, author, true AS is_named FROM deletion WHERE tk = 'e' AND {author}) AS n \
               ON n.target = e.target AND n.author = e.pubkey \
             LEFT ANY JOIN (SELECT target, author, max(del_ca) AS until FROM deletion \
                            WHERE tk = 'a' AND target != '' AND {author} GROUP BY target, author) AS a \
               ON a.target = e.coordinate AND a.author = e.pubkey \
             LEFT ANY JOIN (SELECT author, max(del_ca) AS until, true AS is_asked FROM deletion \
                            WHERE tk = 'v' AND scope = '' AND {author} GROUP BY author) AS v \
               ON v.author = e.pubkey \
             WHERE reason != ''",
            day = self.day,
            end = (i64::from(self.day) + 1) * 86_400,
            to = to.as_str(),
        )
    }
}

/// The 256 first bytes of an author in ranges with at most `most` rows of `requests` each, one byte at least:
/// `requests` has the rows by first byte, in the order of the bytes.
fn slices(requests: &[(u8, u64)], most: u64) -> Vec<(u8, u8)> {
    let mut slices = Vec::new();
    let (mut first, mut held) = (0u8, 0u64);
    for &(byte, rows) in requests {
        if held > 0 && held.saturating_add(rows) > most {
            slices.push((first, byte - 1));
            (first, held) = (byte, 0);
        }
        held = held.saturating_add(rows);
    }
    slices.push((first, u8::MAX));
    slices
}

/// The marked events by partition and reason. With none, no row is written.
pub(super) async fn plan(store: &Store, to: Poorer) -> Result<Plan, Error> {
    #[derive(clickhouse::Row, Deserialize)]
    struct Found {
        p: u32,
        deleted: u64,
        expired: u64,
        vanished: u64,
        richer: u64,
    }
    let Some(marks) = Marks::read(store).await? else {
        return Ok(Plan {
            events: Some(0),
            marked: Some(MarkedDoc::default()),
            ..Plan::default()
        });
    };
    let mut doc = MarkedDoc {
        until: u64::try_from(marks.day).ok().map(date),
        ..MarkedDoc::default()
    };
    let mut richer: Vec<(u32, u64)> = Vec::new();
    for &slice in &marks.slices {
        let found: Vec<Found> = bulk::limited(store.clickhouse())
            .query(&format!(
                "SELECT part AS p, countIf(reason = 'deleted') AS deleted, countIf(reason = 'expired') AS expired, \
                   countIf(reason = 'vanished') AS vanished, countIf(level > '{}') AS richer \
                 FROM ({}) GROUP BY p {PER_PARTITION}",
                to.as_str(),
                marks.select(slice, to)
            ))
            .with_setting("max_bytes_ratio_before_external_join", JOIN_SHARE)
            .fetch_all()
            .await
            .map_err(ch_error("read the marked events"))?;
        for f in found {
            doc.deleted += f.deleted;
            doc.expired += f.expired;
            doc.vanished += f.vanished;
            match richer.iter_mut().find(|(p, _)| *p == f.p) {
                Some((_, n)) => *n += f.richer,
                None => richer.push((f.p, f.richer)),
            }
        }
    }
    richer.sort_unstable();
    let months: Vec<u32> = richer.iter().map(|(p, _)| *p).collect();
    let events = doc.deleted + doc.expired + doc.vanished;
    doc.compaction_bytes = super::parts(store, &["events"])
        .await?
        .iter()
        .filter(|part| months.contains(&part.value))
        .map(|part| part.bytes)
        .sum();
    Ok(Plan {
        form: (events > 0).then_some(Form::Marked(to)),
        bytes: freed(store, "events", to.freed_columns(), &richer).await?,
        months,
        rows: events,
        events: Some(events),
        marked: Some(doc),
        ..Plan::default()
    })
}

/// Step 1: the keys of the marked events, into `prune_keys` with `run` = `id`, under a proof of the lock. The row does
/// not hold the selection, so a run that stopped here ends with the keys that it has, and the next command selects the
/// rest (docs/spec/data.md#marked-level).
pub(super) async fn write(store: &Store, lock: &Lock, id: u64, to: Poorer) -> Result<(), Error> {
    let Some(marks) = Marks::read(store).await? else {
        return Ok(());
    };
    for &slice in &marks.slices {
        lock.prove().await?;
        bulk::limited(store.clickhouse())
            .query(&format!(
                "INSERT INTO prune_keys {COLUMNS} \
                 SELECT {id}, part, kind, pubkey, created_at, id FROM ({}) {PER_PARTITION}",
                marks.select(slice, to)
            ))
            .with_setting("max_partitions_per_insert_block", "0")
            .with_setting("max_bytes_ratio_before_external_join", JOIN_SHARE)
            .execute()
            .await
            .map_err(ch_error("write the keys of the marked events"))?;
    }
    Ok(())
}

/// The keys of the prune `run` in the partition `p`, in windows of at most `MOST_KEYS`, as filters on `created_at` and
/// `id`, by which `prune_keys` is sorted.
async fn windows(store: &Store, run: u64, p: u32) -> Result<Vec<String>, Error> {
    let mut windows = Vec::new();
    let mut from = only(p);
    loop {
        let last: Option<(u64, String)> = bulk::limited(store.clickhouse())
            .query(&format!(
                "SELECT created_at, hex(id) FROM prune_keys FINAL WHERE run = {run} AND {from} \
                 ORDER BY created_at, id LIMIT 1 OFFSET {}",
                MOST_KEYS - 1
            ))
            .fetch_optional()
            .await
            .map_err(ch_error("read the keys of the marked events"))?;
        let Some((at, id)) = last else {
            windows.push(from);
            return Ok(windows);
        };
        // The index of the engine takes `created_at` alone, no pair.
        windows.push(format!(
            "{from} AND created_at <= {at} AND (created_at, id) <= ({at}, unhex('{id}'))"
        ));
        from = format!(
            "{} AND created_at >= {at} AND (created_at, id) > ({at}, unhex('{id}'))",
            only(p)
        );
    }
}

/// The partitions with a key that has no lowered row yet, each with the number of these keys, the smallest partition
/// first.
async fn left(
    store: &Store,
    lowering: Lowering,
    copied: &Copied,
) -> Result<Vec<(u32, u64)>, Error> {
    let mut left = Vec::new();
    let partitions = keys::months(store, lowering.run).await?;
    for p in room::smallest_first(store, "events", partitions).await? {
        let mut rows = 0;
        for window in windows(store, lowering.run, p).await? {
            rows += bulk::limited(store.clickhouse())
                .query(&format!(
                    "SELECT count() FROM events FINAL WHERE {} {PER_PARTITION}",
                    lowering.missing(&window, copied.has(p))
                ))
                .fetch_one::<u64>()
                .await
                .map_err(ch_error("read the events to lower"))?;
        }
        if rows > 0 {
            left.push((p, rows));
        }
    }
    Ok(left)
}

/// The next partition that the steps after `step` write into, and the rows that they write there.
pub(super) async fn next(
    store: &Store,
    lowering: Lowering,
    step: u8,
    copied: &Copied,
) -> Result<Option<(u32, u64)>, Error> {
    if step >= 2 {
        return Ok(None);
    }
    Ok(left(store, lowering, copied).await?.first().copied())
}

/// Step 2: the lowered row of each key, one partition at a time, each under a check of the room of its rows, and each
/// window of its keys under a proof of the lock. A step that runs again writes only the rows still missing, by `copied`.
pub(super) async fn lower(
    store: &Store,
    lock: &Lock,
    lowering: Lowering,
    copied: &mut Copied,
) -> Result<(), Stop> {
    for (p, rows) in left(store, lowering, copied).await? {
        room::check(store, "events", p, Writes::Rows(rows)).await?;
        for window in windows(store, lowering.run, p).await? {
            lock.prove().await?;
            lowering.copy(store, &window, copied.has(p)).await?;
        }
        copied.add(p);
        if let Ok(part) = i32::try_from(p) {
            repeats::add(store.postgres(), Table::Events, part, rows).await?;
        }
    }
    Ok(())
}

/// The end: the mark `repeats.pruned_at` of each partition of the keys, so that maintain compacts it and the old rows
/// leave the disk; before the keys go, so a run that stops between its last row and here marks them when it goes on.
/// Returns the partitions and the events lowered.
pub(super) async fn mark(store: &Store, lock: &Lock, id: u64) -> Result<(Vec<u32>, u64), Error> {
    let months = keys::months(store, id).await?;
    lock.prove().await?;
    let at = clock::now();
    for part in months.iter().filter_map(|p| i32::try_from(*p).ok()) {
        repeats::mark_pruned(store.postgres(), Table::Events, part, at).await?;
    }
    let events = bulk::limited(store.clickhouse())
        .query("SELECT count() FROM prune_keys FINAL WHERE run = ?")
        .bind(id)
        .fetch_one()
        .await
        .map_err(ch_error("count the lowered events"))?;
    Ok((months, events))
}

#[cfg(test)]
mod tests {
    use super::{arg, parse, slices};
    use crate::ops::prune::Poorer;

    // Property: the slices hold each first byte of an author once, in order, and none holds more requests than the
    // limit, but one of a single byte with requests that is above it alone. Source of truth: the counts written here.
    #[test]
    fn slices_hold_each_author_once() {
        assert_eq!(slices(&[], 10), [(0, 255)]);
        assert_eq!(slices(&[(7, 10)], 10), [(0, 255)]);
        let requests = [(0, 4), (3, 6), (4, 1), (9, 30), (200, 1), (255, 10)];
        let cut = slices(&requests, 10);
        assert_eq!(cut, [(0, 3), (4, 8), (9, 199), (200, 254), (255, 255)]);
        let of = |(first, last): &(u8, u8)| -> u64 {
            let held = requests.iter().filter(|(b, _)| (first..=last).contains(&b));
            held.map(|(_, n)| n).sum()
        };
        assert_eq!(cut.iter().map(of).collect::<Vec<_>>(), [10, 1, 30, 1, 10]);
    }

    // Property: the arguments of the row are those of docs/spec/data.md#small-record, and only they read back as this
    // form: not the rows of `--kinds --to`, nor a level that no prune writes.
    #[test]
    fn row_reads_back() {
        assert_eq!(arg(Poorer::Lean), r#"{"marked":true,"to":"lean"}"#);
        for to in [Poorer::Lean, Poorer::Meta] {
            assert_eq!(parse(&arg(to)), Some(to));
        }
        for other in [
            r#"{"kinds":[4],"to":"lean"}"#,
            r#"{"marked":false,"to":"lean"}"#,
            r#"{"marked":true,"to":"full"}"#,
        ] {
            assert_eq!(parse(other), None, "{other}");
        }
    }
}
