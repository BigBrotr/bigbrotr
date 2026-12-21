//! The two record invariants of one insert day (docs/spec/data.md#write-chain, "What each check costs"): when a day is
//! closed (docs/spec/statistics.md#day-job), the check of a closed day into `invariant_day`, and the reads of a range
//! of days that `doctor` runs for the days after the stored ones.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::calendar;
use crate::ops::prune::Run;
use crate::pg::lock::{self, Key};
use crate::pg::rows::invariant_day::{self, Check, Invariant};
use crate::{Error, Store, ch_error, pg_error};

/// The most memory of a check of insert days (docs/spec/data.md#write-chain): above the 4 GB of a reader, for the set
/// of one day's keys (about 0.4 GB at 10 G events) and the read of the other table by those keys.
const DAY_MEMORY: u64 = 8_000_000_000;

/// The memory limit of each read of a check of insert days, of `maintain` and of `doctor`
/// (docs/spec/data.md#write-chain): min(8 GB, `share` / 2), where `share` is the ClickHouse share of `[resources]
/// memory` in bytes (docs/spec/config.md#shares). A read that needs more fails as its own query, and the other half of
/// the share stays for the inserts of the writer and the merges. `None`, with no checked configuration file: 8 GB. At
/// least 1 B: ClickHouse reads `max_memory_usage = 0` as no limit.
pub(super) fn memory(share: Option<u64>) -> u64 {
    share.map_or(DAY_MEMORY, |s| (s / 2).clamp(1, DAY_MEMORY))
}

/// `sql`, a read of a check, with the memory limit `memory`; the limit is a setting of the whole query.
pub(super) fn limited(sql: &str, memory: u64) -> String {
    format!("{sql} SETTINGS max_memory_usage = {memory}")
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
/// in the `created_at` partition `partition` or in all.
#[derive(Clone, Copy, Debug)]
pub(super) struct Days {
    pub(super) after: Option<Day>,
    pub(super) to: Option<Day>,
    pub(super) partition: Option<u32>,
}

impl Days {
    fn one(d: Day) -> Days {
        Days {
            after: Some(d - 1),
            to: Some(d),
            partition: None,
        }
    }

    /// The rows of these days: `ins` in the range and the partition.
    fn rows(self) -> String {
        format!("1{}{}", self.on("ins"), self.partition())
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

/// The keys `(created_at, id)` that break `check` on the days of `days`. Each fault belongs to one day, so the days
/// read one at a time or as one range give the same keys, and the stored days, the open days and `--full` count each
/// fault once:
/// - `sightings_without_event`: a key whose first sighting is on a day of the range and that has no body.
/// - `events_without_sighting`: a body of a day of the range that has no sighting. Its sightings can have a later day:
///   an epoch whose `events` step landed and whose transaction did not is sent again by the next writer, with the
///   insert day of its new seal (`chain::many_months_stopped_between_partitions`).
///
/// The other side is read by the keys of the range: the `(created_at, id)` primary key limits it to their granules.
pub(super) fn keys_sql(check: Invariant, days: Days) -> String {
    let (rows, part) = (days.rows(), days.partition());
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
            "SELECT DISTINCT created_at, id FROM events WHERE {rows} \
             AND (created_at, id) NOT IN (SELECT created_at, id FROM sightings \
               WHERE (created_at, id) IN (SELECT created_at, id FROM events WHERE {rows}){part})"
        ),
    }
}

/// The newest insert day that is closed at `today` (docs/spec/statistics.md#day-job): day *d* is closed when it has
/// ended and each writer that has not stopped has a `batch` row with `ins` > *d*. A writer that has stopped has
/// written all its rows of *d*. Collect has stopped only after its clean stop, when `Store::collect_clean` is true
/// (docs/spec/statistics.md#clean-stop): a free collect lock is not enough, as a live collect can lose its lock
/// session and then write an epoch that it sealed on *d*. A running import has stopped when no session holds its job
/// lock `import:<id>`. A writer that has not stopped and has no `batch` row keeps every day open. A read error is the
/// error of the call and closes no day.
///
/// The mark is read before the `batch` rows: a writer that starts after a true mark writes rows of its own seal days
/// only, which are after every closed day, and a `batch` row read later is only newer.
pub(super) async fn last_closed(store: &Store, today: Day) -> Result<Day, Error> {
    let clean = store.collect_clean().await?;
    let row = store
        .postgres()
        .query_one(
            &format!(
                "SELECT least($1::integer - 1, min(open.top) - 1)::integer FROM ( \
                   SELECT (SELECT coalesce(max(ins), -1) FROM batch WHERE writer = 'collect') AS top WHERE NOT $2 \
                   UNION ALL SELECT (SELECT coalesce(max(ins), -1) FROM batch WHERE writer = j.name) FROM job AS j \
                   WHERE j.name LIKE 'import:%' AND j.state = 'running' AND {}) AS open",
                lock::held_sql("hashtext(j.name)::bigint")
            ),
            &[&today, &clean],
        )
        .await
        .map_err(pg_error("read the writers of the open days"))?;
    Ok(row.get(0))
}

/// Collect stopped without a clean stop and has not started since (docs/spec/cli.md#doctor, `collect-unclean-stop`):
/// the first insert day that it keeps open, which is before `today`, and the W of its last `batch` row,
/// `YYYY-MM-DD HH:MM:SS UTC`. `None` while the mark is set, while a session holds the collect lock, with no `batch`
/// row of collect (nothing of collect was acknowledged; a cut first epoch is the warning `epoch-cut`), or when its
/// last batch is of today. One statement, so one snapshot of the mark, the lock and the rows.
pub(super) async fn unclean_stop(
    pg: &tokio_postgres::Client,
    today: Day,
) -> Result<Option<(Day, String)>, Error> {
    let row = pg
        .query_opt(
            &format!(
                "SELECT ins, to_char(w AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS \"UTC\"') FROM \
                   (SELECT ins, w FROM batch WHERE writer = 'collect' ORDER BY epoch DESC LIMIT 1) AS last \
                 WHERE ins < $1 AND NOT (SELECT clean FROM collect_stop WHERE id = 1) AND NOT {}",
                Key::COLLECT.held_sql()
            ),
            &[&today],
        )
        .await
        .map_err(pg_error("read the clean-stop mark of collect"))?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// The newest insert day up to `up_to` with both checks in `invariant_day`; `None` with none.
pub(super) async fn last_checked(
    pg: &tokio_postgres::Client,
    up_to: Day,
) -> Result<Option<Day>, Error> {
    let row = pg
        .query_one(
            "SELECT max(ins) FROM (SELECT ins FROM invariant_day WHERE ins <= $1 GROUP BY ins HAVING count(*) = 2) AS whole",
            &[&up_to],
        )
        .await
        .map_err(pg_error("read the last checked insert day"))?;
    Ok(row.get(0))
}

/// The closed insert days at `today` that have no stored check yet, oldest first: from the day after the last
/// checked one (with none, from the first insert day of the record) to the newest closed day. `maintain` checks
/// them in this order with `check_day`, so the checked days have no gap.
pub async fn closed_days(store: &Store, today: Day) -> Result<Vec<Day>, Error> {
    let pg = store.postgres();
    let from = match last_checked(pg, Day::MAX).await? {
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

/// Runs the two checks of the closed day `d` and writes one `invariant_day` row each, with the time it took; a check
/// run again replaces its row. The caller gives a closed day (`closed_days`): no epoch of it is in flight, so one
/// read is the count. Each read has the memory limit of `memory(Some(share))`, with `share` the ClickHouse share of
/// the file of the caller; a read over it is the error of the call, and no row is written. `None`, and no row, while
/// a `prune` or `keep` action is `running` before or after the reads: between its steps the two checks can count what
/// the action removes in part (docs/spec/data.md#prune-restart), and a stored count is never read again.
pub async fn check_day(
    store: &Store,
    d: Day,
    at: SystemTime,
    share: u64,
) -> Result<Option<[Check; 2]>, Error> {
    if !Run::running(store).await?.is_empty() {
        return Ok(None);
    }
    let memory = memory(Some(share));
    let mut checks = Vec::with_capacity(CHECKS.len());
    for name in CHECKS {
        let start = Instant::now();
        let value: u64 = store
            .clickhouse()
            .query(&limited(
                &format!("SELECT count() FROM ({})", keys_sql(name, Days::one(d))),
                memory,
            ))
            .fetch_one()
            .await
            .map_err(ch_error(format!(
                "check {} of {} with a memory limit of {memory} B",
                name.as_str(),
                date(d)
            )))?;
        checks.push(Check {
            ins: d,
            name,
            value: i64::try_from(value).unwrap_or(i64::MAX),
            checked_at: at,
            ms: i32::try_from(start.elapsed().as_millis()).unwrap_or(i32::MAX),
        });
    }
    if !Run::running(store).await?.is_empty() {
        return Ok(None);
    }
    for c in &checks {
        invariant_day::put(store.postgres(), c).await?;
    }
    Ok(checks.try_into().ok())
}

/// The stored checks up to `to`, in the order of `CHECKS`: per check the sum of `value` and the days whose value is
/// above 0.
pub(super) async fn stored(
    pg: &tokio_postgres::Client,
    to: Day,
) -> Result<[(u64, Vec<Day>); 2], Error> {
    let mut out: [(u64, Vec<Day>); 2] = Default::default();
    for row in pg
        .query(
            "SELECT name, sum(value)::bigint, \
               coalesce(array_agg(ins ORDER BY ins) FILTER (WHERE value > 0), '{}') \
             FROM invariant_day WHERE ins <= $1 GROUP BY name",
            &[&to],
        )
        .await
        .map_err(pg_error("read the stored invariant checks"))?
    {
        let name: Invariant = row.get(0);
        let i = usize::from(name == CHECKS[1]);
        out[i] = (u64::try_from(row.get::<_, i64>(1)).unwrap_or(0), row.get(2));
    }
    Ok(out)
}

/// `YYYY-MM-DD` of an insert day. An insert day is a `UInt16` of the record, never below 0.
pub(super) fn date(d: Day) -> String {
    let (year, month, day) = calendar::civil(u64::try_from(d).unwrap_or(0));
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::{date, memory};

    // Property: the memory limit of a check is min(8 GB, share / 2), 8 GB with no share, and never 0, which ClickHouse
    // reads as no limit. Source of truth: the rule of docs/spec/data.md#write-chain; the share of `"6GB"` of
    // docs/spec/config.md#shares, 2.39 GB; `max_memory_usage` in the ClickHouse settings documentation ("0 means
    // unlimited").
    #[test]
    fn memory_of_a_check() {
        assert_eq!(memory(None), 8_000_000_000);
        assert_eq!(memory(Some(0)), 1);
        assert_eq!(memory(Some(1)), 1);
        assert_eq!(memory(Some(2_388_560_138)), 1_194_280_069);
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
