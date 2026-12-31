//! The two record invariants per insert day (docs/spec/data.md#write-chain, "What each check costs"): when a day is
//! closed (docs/spec/statistics.md#day-job), the rows of `invariant_day` that the pass of the day job gives, and the
//! reads of a range of days that `doctor` runs for the open days.

use std::fmt;
use std::ops::RangeInclusive;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::calendar;
use crate::client::{Client, Query};
use crate::lookup::Limit;
use crate::ops::prune::kept;
use crate::ops::{OFF_DAYS, sighted};
use crate::pg::Again;
use crate::pg::lock::Key;
use crate::pg::rows::invariant_day::{self, Check, Invariant};
use crate::pg::rows::job;
use crate::pg::rows::open_epoch::BodyWriter;
use crate::{Error, Store, ch_error, pg_error};

/// The most memory of a check of insert days (docs/spec/data.md#write-chain): above the 4 GB of a reader; a part of the
/// keys has at most this / `KEY_BYTES` rows.
const DAY_MEMORY: u64 = 8_000_000_000;

/// The memory of one key in a read of a check: the most measured and 20 % above it, rounded up
/// (docs/spec/data.md#write-chain). Measured on the engines of `compose.yaml` from 1.05 M to 6.3 M keys: at most 808
/// B per key of `sightings_without_event` (1.59 GiB at 2.11 M keys) and 819 B of `events_without_sighting`, where
/// `prune_kept` names each key and each one has a sighting too; 528 B where it names none. It moves with the hash tables
/// of the read, which double at powers of two of its keys: 423 B at 6.3 M keys.
const KEY_BYTES: u64 = 1_000;

/// The memory limit of each read of a check of insert days (docs/spec/data.md#write-chain): min(8 GB, `share` / 2),
/// where `share` is the ClickHouse share of `[resources] memory` in bytes (docs/spec/config.md#shares). A read that
/// needs more fails as its own query, and the other half of the share stays for the inserts of the writer and the
/// merges. `None`, with no checked configuration file: 8 GB. At least 1 B: ClickHouse reads `max_memory_usage = 0` as
/// no limit.
pub(super) fn memory(share: Option<u64>) -> u64 {
    share.map_or(DAY_MEMORY, |s| (s / 2).clamp(1, DAY_MEMORY))
}

/// `memory` from the limit that the server has now, for a command with no checked configuration file.
pub(in crate::ops) async fn memory_of(ch: &Client) -> Result<u64, Error> {
    let limit =
        "SELECT toUInt64(value) FROM system.server_settings WHERE name = 'max_server_memory_usage'";
    let limit = ch.query(limit).fetch_one().await;
    let limit: u64 = limit.map_err(ch_error("read the memory limit of ClickHouse"))?;
    Ok(memory((limit > 0).then_some(limit)))
}

/// The most rows of the record that one read of a run without `--full` takes (start value): a read of 4 M keys is a second
/// or two of two threads beside a busy writer, and a day of a small installation fits.
pub(super) const ROWS: u64 = 4_000_000;

/// The settings of the reads of one run, for the end of a statement; they hold for the whole of it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    pub(super) memory: u64,
    /// The bound of a read, in rows and in seconds: a read over it fails (`over`), and `doctor` reads something smaller.
    bound: Option<(u64, u64)>,
}

impl Limits {
    /// `doctor --full`: every row.
    pub(super) fn full(memory: u64) -> Limits {
        Limits {
            memory,
            bound: None,
        }
    }

    /// `doctor`.
    pub(super) fn bounded(memory: u64, rows: u64, seconds: u64) -> Limits {
        Limits {
            memory,
            bound: Some((rows, seconds)),
        }
    }

    /// `sql` with these settings.
    pub(super) fn on(self, sql: &str) -> String {
        format!("{sql} SETTINGS {self}")
    }

    /// `ch` with the memory limit and the CPU share, and no bound: for the statements of another module.
    pub(super) fn client(self, ch: &Client) -> Client {
        ch.clone()
            .with_setting("max_memory_usage", self.memory.to_string())
            .with_setting("workload", WORKLOAD)
    }
}

/// The CPU share of the reads of the operator (docs/spec/flow.md#jobs-limits).
const WORKLOAD: &str = "reads_operator";

/// The settings alone, for a statement that has a `SETTINGS` of its own. A read of `doctor` is in the CPU share of the
/// reads of the operator.
impl fmt::Display for Limits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "max_memory_usage = {}, workload = '{WORKLOAD}'",
            self.memory
        )?;
        // Two threads: the cores that the writer uses are not free, whatever their number is.
        if let Some((rows, seconds)) = self.bound {
            write!(
                f,
                ", max_threads = 2, max_rows_to_read = {rows}, max_execution_time = {seconds}"
            )?;
        }
        Ok(())
    }
}

/// True when a read ended at its bound of rows or time.
pub(super) fn over(e: &Error) -> bool {
    matches!(e, Error::ClickHouse { source, .. }
        if matches!(Limit::of(source), Some(Limit::Rows | Limit::Time)))
}

/// An insert day: days since 1970-01-01 UTC, the column `ins`.
pub type Day = i32;

/// The two checks, in the order of the document.
pub(super) const CHECKS: [Invariant; 2] = [
    Invariant::SightingsWithoutEvent,
    Invariant::EventsWithoutSighting,
];

/// The insert day of now, UTC.
pub(super) fn today() -> Day {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400);
    Day::try_from(days).unwrap_or(Day::MAX)
}

/// The insert days that one read covers: after `after` (from the first when `None`) up to `to` (no end when `None`),
/// in the `created_at` partition `partition` or in all, and of the keys in the part `keys` or of all.
#[derive(Clone, Copy, Debug)]
pub(super) struct Days {
    pub(super) after: Option<Day>,
    pub(super) to: Option<Day>,
    pub(super) partition: Option<u32>,
    /// The keys `[lo, hi]` of `sightings`, by `place`.
    pub(super) keys: Option<(u128, u128)>,
    /// From this insert day on an event can still wait for its sightings (`unread_folder`).
    pub(super) unread: Option<Day>,
}

impl Days {
    /// The rows of these days: `ins` in the range, the partition and the part of the keys.
    fn rows(self) -> String {
        format!("1{}{}", self.on("ins"), self.within())
    }

    /// The partition and the part of the keys. The part is a range of `(created_at, id)`, the key of `sightings`, so
    /// a read of that table takes the granules of the part only, and one of `events` leaves out the months outside it.
    fn within(self) -> String {
        let keys = self.keys.map_or(String::new(), |(lo, hi)| {
            let ((from, first), (to, last)) = (split(lo), split(hi));
            let ids = if from == to && (first, last) != (0, u64::MAX) {
                format!(
                    " AND id BETWEEN toFixedString(unhex('{first:016x}{:048x}'), 32) \
                     AND toFixedString(unhex('{last:016x}{}'), 32)",
                    0,
                    "f".repeat(48)
                )
            } else {
                String::new()
            };
            format!(" AND created_at BETWEEN {from} AND {to}{ids}")
        });
        self.partition() + &keys
    }

    /// `column` in the range of days.
    fn on(self, column: &str) -> String {
        let after = self
            .after
            .map_or(String::new(), |d| format!(" AND {column} > {d}"));
        let to = self
            .to
            .map_or(String::new(), |d| format!(" AND {column} <= {d}"));
        after + &to
    }

    fn partition(self) -> String {
        self.partition
            .map_or(String::new(), |p| format!(" AND _partition_id = '{p}'"))
    }
}

/// `created_at` and the first 8 bytes of the id of a place in the order of `sightings`: `created_at` in the high 64 bits,
/// the bytes in the low ones, big-endian, so the places have the order of the key.
fn split(place: u128) -> (u64, u64) {
    let low = u64::try_from(place & u128::from(u64::MAX)).unwrap_or(u64::MAX);
    (u64::try_from(place >> 64).unwrap_or(u64::MAX), low)
}

/// A span of the keys of `sightings`, by their places (`split`): from `lo`, 2^(`shift` + 16) places, read in 2^16
/// buckets of 2^`shift` places each. At a `shift` of 64 or more a bucket is a range of `created_at`; below it, a range of
/// the ids of one second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    lo: u128,
    shift: u32,
}

impl Span {
    /// Every key.
    const ALL: Span = Span { lo: 0, shift: 112 };

    fn hi(self) -> u128 {
        self.lo | (u128::MAX >> (112 - self.shift))
    }

    /// The bucket of a row, as an expression of its columns: the 16 bits of its place above `shift`.
    fn bucket(self) -> String {
        if self.shift >= 64 {
            format!(
                "bitAnd(bitShiftRight(created_at, {}), 65535)",
                self.shift - 64
            )
        } else {
            format!(
                "bitAnd(bitShiftRight(reinterpretAsUInt64(reverse(left(id, 8))), {}), 65535)",
                self.shift
            )
        }
    }
}

/// The parts of the span `span`, from its buckets (`(number in the span, rows)`, in order, a bucket with no row absent):
/// the ranges `[lo, hi]` of the places that one read takes, each with at most `most` rows, and the buckets over `most`
/// rows to count again by smaller buckets. Together they cover the span, each place once, so a key that comes after the
/// count is read too. A bucket of one place over `most` rows (`shift` 0) is a part of its own.
fn pack(span: Span, buckets: &[(u16, u64)], most: u64) -> (Vec<(u128, u128)>, Vec<Span>) {
    let (mut parts, mut deeper) = (Vec::new(), Vec::new());
    // The start of the open part (`None` after the last id) and its rows.
    let (mut start, mut rows) = (Some(span.lo), 0);
    for &(bucket, n) in buckets {
        let Some(from) = start else { break };
        let lo = span.lo | u128::from(bucket) << span.shift;
        if n > most && span.shift > 0 {
            if lo > from {
                parts.push((from, lo - 1));
            }
            deeper.push(Span {
                lo,
                shift: span.shift - 16,
            });
            (start, rows) = ((lo | ((1 << span.shift) - 1)).checked_add(1), 0);
        } else if rows > 0 && rows + n > most {
            parts.push((from, lo - 1));
            (start, rows) = (Some(lo), n);
        } else {
            rows += n;
        }
    }
    if let Some(from) = start.filter(|s| *s <= span.hi()) {
        parts.push((from, span.hi()));
    }
    (parts, deeper)
}

/// The parts of `days` that `check` reads one at a time, each with at most `memory` / `KEY_BYTES` rows of the table
/// whose keys it reads, so each read stays under its limit at any number of open days (docs/spec/data.md#write-chain).
/// A key has one part, and each fault belongs to one key, so the parts give the same keys as one read. The rows are
/// counted per bucket of the key of `sightings`; a bucket over the rows of a part is counted again by smaller buckets.
/// `[days]` when all its rows fit in one part. `read`: the query of a text; `at`: what the read is called in an error.
pub(super) async fn parts(
    read: impl Fn(&str) -> Query,
    check: Invariant,
    days: Days,
    limits: Limits,
    at: &str,
) -> Result<Vec<Days>, Error> {
    let most = (limits.memory / KEY_BYTES).max(1);
    let table = match check {
        Invariant::SightingsWithoutEvent => "sightings",
        Invariant::EventsWithoutSighting => "events",
    };
    let mut parts = Vec::new();
    let mut todo = vec![Span::ALL];
    while let Some(span) = todo.pop() {
        let keys = (span != Span::ALL).then(|| (span.lo, span.hi()));
        let buckets: Vec<(u16, u64)> = read(&limits.on(&format!(
            "SELECT toUInt16({}) AS b, count() FROM {table} WHERE {} GROUP BY b ORDER BY b",
            span.bucket(),
            read_rows(check, Days { keys, ..days })
        )))
        .fetch_all()
        .await
        .map_err(ch_error(at))?;
        if span == Span::ALL && buckets.iter().map(|b| b.1).sum::<u64>() <= most {
            return Ok(vec![days]);
        }
        let (whole, deeper) = pack(span, &buckets, most);
        parts.extend(whole.into_iter().map(|k| Days {
            keys: Some(k),
            ..days
        }));
        todo.extend(deeper);
    }
    Ok(parts)
}

/// The import of a folder that did not end, the first one to start, and the insert day of its start: a folder brings its
/// sightings after its last event, so what an event of these days lacks is not known until the import ends.
pub async fn unread_folder(store: &Store) -> Result<Option<(BodyWriter, Day)>, Error> {
    store
        .postgres_run(Again::Always, |pg| job::first_unended(pg, true))
        .await
}

/// `ins` of the events whose sightings are here, where `unread` is the day of `unread_folder`.
pub(super) fn read_before(unread: Option<Day>) -> String {
    unread.map_or(String::new(), |day| format!(" AND ins < {day}"))
}

/// The rows of `days` whose keys `check` reads, in the table of its keys. `events_without_sighting` leaves out the
/// insert days of `unread`, and those and the months whose bodies have no sighting by design (`sighted`). Each read of the
/// check reads `config_log` again, so a period that collect starts while doctor reads is left out of the second read too.
fn read_rows(check: Invariant, days: Days) -> String {
    match check {
        Invariant::SightingsWithoutEvent => days.rows(),
        Invariant::EventsWithoutSighting => {
            let read = read_before(days.unread);
            format!("{}{read} AND {}", days.rows(), sighted())
        }
    }
}

/// The keys `(created_at, id)` that break `check` on the days of `days`. Each fault belongs to one day, so the days
/// read one at a time or as one range give the same keys, and the stored days, the open days and `--full` count each
/// fault once:
/// - `sightings_without_event`: a key whose first sighting is on a day of the range and that has no body.
/// - `events_without_sighting`: a body of a day of the range with provenance `all` that has no sighting. Its sightings
///   can have a later day: an epoch whose `events` step landed and whose transaction did not is sent again by the next
///   writer, with the insert day of its new seal (`chain::many_months_stopped_between_partitions`). A body of a month
///   whose sightings `prune --provenance` removed is no fault: it counts "outside removed months"
///   (docs/spec/data.md#write-chain). Nor is one that `prune --import` kept: `prune_kept` names each one.
///
/// The other side is read by the keys of the range: the `(created_at, id)` primary key limits it to their granules.
pub(super) fn keys_sql(check: Invariant, days: Days) -> String {
    let (rows, part) = (read_rows(check, days), days.within());
    match check {
        Invariant::SightingsWithoutEvent => format!(
            "SELECT created_at, id FROM sightings \
             WHERE (created_at, id) IN (SELECT created_at, id FROM sightings WHERE {rows}){part} \
             GROUP BY created_at, id HAVING 1{first} \
             AND (created_at, id) NOT IN (SELECT created_at, id FROM events \
               WHERE (created_at, id) IN (SELECT created_at, id FROM sightings WHERE {rows}){part})",
            first = days.on("min(ins)"),
        ),
        Invariant::EventsWithoutSighting => format!(
            "SELECT DISTINCT created_at, id FROM events WHERE {}",
            unsighted(days)
        ),
    }
}

/// The bodies of `events_without_sighting` (`keys_sql`), as a filter of `events`.
fn unsighted(days: Days) -> String {
    let rows = read_rows(Invariant::EventsWithoutSighting, days);
    format!(
        "{rows} AND {unnamed} AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings \
           WHERE (created_at, id) IN (SELECT created_at, id FROM events WHERE {rows}){part})",
        unnamed = kept::unnamed(&days.rows()),
        part = days.within(),
    )
}

/// The bodies of `events_without_sighting` from the insert day `from` on, for `restore`, which removes them: the filters of
/// the parts that `memory` holds (`parts`).
pub(in crate::ops) async fn unsighted_from(
    ch: &Client,
    from: Day,
    memory: u64,
) -> Result<Vec<String>, Error> {
    let days = Days {
        after: Some(from - 1),
        to: None,
        partition: None,
        keys: None,
        unread: None,
    };
    let (check, limits) = (Invariant::EventsWithoutSighting, Limits::full(memory));
    let at = "count the events that must have a sighting";
    let parts = parts(|sql| ch.query(sql), check, days, limits, at).await?;
    Ok(parts.into_iter().map(unsighted).collect())
}

/// The newest insert day that is closed at `today` (docs/spec/statistics.md#day-job): day *d* is closed when it has
/// ended and each writer that has not stopped has a `batch` row with `ins` > *d*: a writer has one epoch in flight. The
/// day is that of the `batch` row, never that of an open number, which can be a later day than the seal of its epoch
/// (docs/spec/flow.md#epoch-number, rule 1). Each lane of collect is a writer: it seals an epoch
/// at each epoch length, also an empty one, so a lane with nothing to write closes the day too. A writer that has
/// stopped has written all its rows of *d*. Collect has stopped only after its clean stop, when `Store::collect_clean`
/// is true (docs/spec/statistics.md#clean-stop): a free collect lock is not enough, as a live collect can lose its lock
/// session and then write an epoch that it sealed on *d*. A running import has stopped here when no session holds its
/// job lock and no number of it is open: the last insert of a killed one lands after its lock is free, and its number
/// is released only when that insert has ended (docs/spec/data.md#writer-stopped). A writer that has not stopped and
/// has no `batch` row keeps every day open. A read error is the error of the call and closes no day.
///
/// The mark and the imports are read before the `batch` rows: a writer that starts after them writes rows of its own
/// seal days only, which are after every closed day, and a `batch` row read later is only newer.
///
/// A day with rows in `live_journal` is not closed: a power cut can take rows of it that are acknowledged, and the next
/// start of collect writes them again (docs/spec/flow.md#one-sync).
pub async fn last_closed(store: &Store, today: Day) -> Result<Day, Error> {
    let clean = store.collect_clean().await?;
    let imports = store.writing_imports().await?.into_iter();
    let mut writers: Vec<String> = imports
        .map(|run| BodyWriter::Import(run).to_string())
        .collect();
    if !clean {
        writers.extend(["live", "bulk"].map(str::to_owned));
    }
    let row = store
        .postgres()
        .query_one(
            "SELECT least($1::integer - 1, min(open.top) - 1)::integer FROM ( \
               SELECT (SELECT coalesce(max(ins), -1) FROM batch WHERE writer = open.name) AS top \
               FROM unnest($2::text[]) AS open (name) \
               UNION ALL SELECT min(ins) FROM live_journal) AS open",
            &[&today, &writers],
        )
        .await
        .map_err(pg_error("read the writers of the open days"))?;
    Ok(row.get(0))
}

/// Collect stopped without a clean stop and has not started since (docs/spec/cli.md#doctor, `collect-unclean-stop`):
/// the first insert day that one of its lanes keeps open, which is before `today`, and the W of the last `batch` row of
/// the live lane, `YYYY-MM-DD HH:MM:SS UTC`. `None` while the mark is set, while a session holds the collect lock, with
/// no `batch` row of collect (nothing of collect was acknowledged; a cut first epoch is the warning `epoch-cut`), when
/// the last batch of each lane is of today, or while a session holds `prune_pause`: a collect that starts in the pause
/// of a prune clears the mark, frees its lock and waits (docs/spec/collect.md#prune-pause, step 4). One statement, so
/// one snapshot of the mark, the locks and the rows.
pub(super) async fn unclean_stop(
    pg: &tokio_postgres::Client,
    today: Day,
) -> Result<Option<(Day, String)>, Error> {
    let row = pg
        .query_opt(
            &format!(
                "SELECT ins, to_char(w AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS \"UTC\"') FROM \
                   (SELECT min(top.ins) AS ins, \
                      coalesce(max(top.w) FILTER (WHERE lane.name = 'live'), max(top.w)) AS w \
                    FROM unnest(ARRAY['live', 'bulk']) AS lane (name), LATERAL \
                      (SELECT ins, w FROM batch WHERE writer = lane.name ORDER BY epoch DESC LIMIT 1) AS top) AS last \
                 WHERE ins < $1 AND NOT (SELECT clean FROM collect_stop WHERE id = 1) AND NOT {} AND NOT {}",
                Key::COLLECT.held_sql(),
                Key::PRUNE_PAUSE.held_sql()
            ),
            &[&today],
        )
        .await
        .map_err(pg_error("read the clean-stop mark of collect"))?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// The closed insert days at `today` that have no stored check yet, oldest first: from the day after the last
/// checked one (with none, from the first insert day of the record) to the newest closed day. The day job checks
/// them in this order, so the checked days have no gap. A check of a day that has not ended is of a clock that was ahead,
/// and it goes: the day is checked when it has ended.
pub async fn closed_days(store: &Store, today: Day) -> Result<Vec<Day>, Error> {
    let pg = store.postgres();
    invariant_day::forget_from(pg, today).await?;
    let from = match invariant_day::last_whole(pg, Day::MAX).await? {
        Some(d) => d + 1,
        None => {
            let first: (Option<u16>, Option<u16>) = store
                .clickhouse()
                .query("SELECT (SELECT minOrNull(ins) FROM events), (SELECT minOrNull(ins) FROM sightings)")
                .fetch_one()
                .await
                .map_err(ch_error("read the first insert day"))?;
            match first.0.into_iter().chain(first.1).min() {
                Some(d) => Day::from(d),
                None => return Ok(Vec::new()),
            }
        }
    };
    Ok((from..=last_closed(store, today).await?).collect())
}

/// Whether the insert day `day` is closed at `today`. A day with a stored check was closed, so it stays closed for a
/// writer that starts again after it; one of `today` or later says nothing (`closed_days`).
pub async fn is_closed(store: &Store, day: Day, today: Day) -> Result<bool, Error> {
    if day >= today {
        return Ok(false);
    }
    let checked = invariant_day::last_whole(store.postgres(), today - 1).await?;
    Ok(checked >= Some(day) || last_closed(store, today).await? >= day)
}

/// The id of the last `prune` or `keep` action, 0 with none; `None` while one is `running`. Between its steps the two
/// checks can count what it removes in part (docs/spec/data.md#prune-restart), and a pass reads the bodies some time
/// before it counts them: with another answer after the count than before the pass, the count is not stored, because a
/// stored one is never read again.
pub async fn last_removal(store: &Store) -> Result<Option<u64>, Error> {
    let (last, running): (u64, u64) = store
        .clickhouse()
        .query("SELECT max(id), countIf(state = 'running') FROM prune_log FINAL")
        .fetch_one()
        .await
        .map_err(ch_error("read the last prune action"))?;
    Ok((running == 0).then_some(last))
}

/// The insert days `from` to `to` on which collect wrote no sightings for its bodies (`OFF_DAYS`), in order. A period
/// with no end has every later day, more than one parameter of a statement can hold.
pub async fn off_days(store: &Store, (from, to): (u16, u16)) -> Result<Vec<u16>, Error> {
    store
        .clickhouse()
        .query(&format!(
            "SELECT DISTINCT off FROM ({OFF_DAYS}) WHERE off BETWEEN ? AND ? ORDER BY off"
        ))
        .bind(from)
        .bind(to)
        .fetch_all()
        .await
        .map_err(ch_error("read the days without provenance"))
}

/// Writes the two checks of each closed insert day of `days`, which one pass of the day job read together in `took`
/// (docs/spec/statistics.md#day-job): `found` has the faults, more than one row for a day added up, and a day with no
/// row of a check has none. A day checked again replaces its rows. In the order of the days, so the checked days have
/// no gap.
pub async fn put_checks(
    store: &Store,
    days: RangeInclusive<Day>,
    found: &[(Day, Invariant, u64)],
    at: SystemTime,
    took: Duration,
) -> Result<(), Error> {
    let of_a_day = took.as_millis() / u128::try_from(days.clone().count().max(1)).unwrap_or(1);
    for ins in days {
        for name in CHECKS {
            let of = found.iter().filter(|(d, n, _)| *d == ins && *n == name);
            let check = Check {
                ins,
                name,
                value: i64::try_from(of.map(|f| f.2).sum::<u64>()).unwrap_or(i64::MAX),
                checked_at: at,
                ms: i32::try_from(of_a_day).unwrap_or(i32::MAX),
            };
            invariant_day::put(store.postgres(), &check).await?;
        }
    }
    Ok(())
}

/// The stored checks up to `to`, in the order of `CHECKS`: per check the sum of `value` and the days whose value is
/// above 0.
pub(super) async fn stored(
    pg: &tokio_postgres::Client,
    to: Day,
) -> Result<[(u64, Vec<Day>); 2], Error> {
    let mut out: [(u64, Vec<Day>); 2] = Default::default();
    for sum in invariant_day::sums(pg, to).await? {
        let i = usize::from(sum.name == CHECKS[1]);
        out[i] = (u64::try_from(sum.value).unwrap_or(0), sum.days);
    }
    Ok(out)
}

/// `YYYY-MM-DD` of an insert day. An insert day is a `UInt16` of the record, never below 0.
pub(super) fn date(d: Day) -> String {
    calendar::date(u64::try_from(d).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;

    use super::{Span, date, memory, pack};

    /// Ranges `[lo, hi]` cover `[from, to]`, each value once.
    fn covers(mut ranges: Vec<(u128, u128)>, from: u128, to: u128) {
        ranges.sort_unstable();
        let mut next = Some(from);
        for (lo, hi) in ranges {
            assert_eq!(Some(lo), next, "a gap or an overlap before {lo}");
            assert!(lo <= hi);
            next = hi.checked_add(1);
        }
        assert_eq!(next, to.checked_add(1), "the end is not covered");
    }

    /// The place of a key of the group `group`: any place, the seconds of one day, the ids of one second, ids of it that
    /// share 6 bytes, or one place, so that the split goes to each depth.
    fn place(group: u8, bits: u128) -> u128 {
        const SECOND: u128 = 1_800_000_000;
        match group {
            0 => bits,
            1 => (SECOND + (bits >> 64) % 86_400) << 64 | bits & u128::from(u64::MAX),
            2 => SECOND << 64 | bits >> 64,
            3 => SECOND << 64 | 0x0123_4567_89ab << 16 | bits >> 112,
            _ => SECOND << 64 | 0x1234_5678_9abc_def0,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        // Property (hostile input: any `created_at`, many events in one second, ids that share 6 or 8 bytes): the split
        // of the keys into parts, followed from all keys down to buckets of one place, gives parts that cover every
        // place once, so a key that comes after the count is read too; at each step the parts and the spans counted
        // again cover the span; a span counted again holds more than `most` rows; and each part holds at most `most`
        // rows, or rows of one place only, which no smaller bucket can split. Source of truth: the rows of each range
        // counted here from the places one by one, not from the buckets.
        #[test]
        fn parts_cover_every_id_once(
            keys in prop::collection::vec((0u8..5, any::<u128>(), 1u64..5), 0..400),
            most in 1u64..60,
        ) {
            let keys: Vec<(u128, u64)> = keys.into_iter().map(|(g, b, n)| (place(g, b), n)).collect();
            let rows = |lo: u128, hi: u128| -> u64 {
                keys.iter().filter(|(v, _)| (lo..=hi).contains(v)).map(|(_, n)| n).sum()
            };
            let mut parts = Vec::new();
            let mut todo = vec![Span::ALL];
            while let Some(span) = todo.pop() {
                let mut buckets = BTreeMap::new();
                for (v, n) in keys.iter().filter(|(v, _)| (span.lo..=span.hi()).contains(v)) {
                    *buckets.entry(u16::try_from(v >> span.shift & 0xffff).unwrap()).or_insert(0) += n;
                }
                let (whole, deeper) = pack(span, &buckets.into_iter().collect::<Vec<_>>(), most);
                covers(
                    whole.iter().copied().chain(deeper.iter().map(|d| (d.lo, d.hi()))).collect(),
                    span.lo,
                    span.hi(),
                );
                for d in &deeper {
                    prop_assert!(rows(d.lo, d.hi()) > most, "{d:?}");
                }
                parts.extend(whole);
                todo.extend(deeper);
            }
            covers(parts.clone(), 0, u128::MAX);
            for (lo, hi) in parts {
                let values: Vec<u128> = keys.iter().map(|(v, _)| *v).filter(|v| (lo..=hi).contains(v)).collect();
                prop_assert!(
                    rows(lo, hi) <= most || values.iter().all(|v| *v == values[0]),
                    "part [{lo}, {hi}]: {} rows",
                    rows(lo, hi)
                );
            }
        }
    }

    // Property: the memory limit of a check is min(8 GB, share / 2), 8 GB with no share, and never 0, which ClickHouse
    // reads as no limit. Source of truth: the rule of docs/spec/data.md#write-chain; the share of `"3GB"` of
    // docs/spec/config.md#shares, 1.43 GB; `max_memory_usage` in the ClickHouse settings documentation ("0 means
    // unlimited").
    #[test]
    fn memory_of_a_check() {
        assert_eq!(memory(None), 8_000_000_000);
        assert_eq!(memory(Some(0)), 1);
        assert_eq!(memory(Some(1)), 1);
        assert_eq!(memory(Some(1_434_299_809)), 717_149_904);
        assert_eq!(memory(Some(15_999_999_998)), 7_999_999_999);
        assert_eq!(memory(Some(16_000_000_002)), 8_000_000_000);
        assert_eq!(memory(Some(u64::MAX)), 8_000_000_000);
    }

    // Property: an insert day prints as its UTC date. Source of truth: `date -u -d @<d * 86400>` of GNU date.
    #[test]
    fn date_of_an_insert_day() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(20_796), "2026-12-09");
        assert_eq!(date(19_782), "2024-02-29");
        assert_eq!(date(11_016), "2000-02-29");
    }
}
