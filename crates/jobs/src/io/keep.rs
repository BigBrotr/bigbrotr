//! `keep` (docs/spec/config.md#keep): the removal of the oldest whole `created_at` months, past a duration or above a
//! size. A round names one month in the job row `keep` (docs/spec/data.md#postgresql), which `status` shows, and a round
//! 24 h later removes it through `store::ops::prune::keep`, the one place that knows the tables of a month.
//!
//! Nothing fetches a removed month again, so each doubt keeps the month: a duration counts from the end of the record
//! and not from a clock ahead of it, a date in the future moves neither that end nor the 3 newest months, an announcement
//! whose time makes no sense is made again, and each round asks again whether `keep` still wants the month that it
//! announced.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::KeepNext;
use bigbrotr_core::{clock, unix_ms};
use bigbrotr_store::governor::{self, Bulk};
use bigbrotr_store::locator::Locator;
use bigbrotr_store::ops::LOCATORS;
use bigbrotr_store::ops::prune::{self, Goes, Kept, Month, statistics};
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::{Store, disk};
use clickhouse::{RowOwned, RowRead};

use crate::Error;
use crate::stats::day;
use crate::stats::run::{self, FROM_EVENTS, Job, Session, pg_failed};

/// The job row of the announcement, and the job lock of a round.
pub const JOB: &str = "keep";
const DAY_MS: i64 = 86_400_000;
/// An announcement counts up to this long after its time: maintain can miss some rounds. An older one was made for a
/// record of another time, or the clock jumped.
const LATE_MS: i64 = 7 * DAY_MS;
/// The newest months, which never go; the shortest duration.
pub const NEWEST: u32 = 3;
/// A month is small below this part of the bytes of the newest months: a tenth of a month (docs/spec/config.md#keep). A
/// removal pauses collect and builds the locators again whatever it frees.
const SMALL: u64 = 30;
/// Months are numbered from the year 0. The record has a partition for each month from 2020-01 to 2039-12
/// (docs/spec/data.md#partitions).
const EPOCH: u32 = 1970 * 12;
const FIRST: u32 = 2020 * 12;
const END: u32 = 2040 * 12;
/// Between two reads of the go-ahead, as the other jobs.
const POLL: Duration = Duration::from_secs(1);

/// The key `keep` of `[collect]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keep {
    /// The value as the file has it, which the announcement shows.
    pub written: String,
    pub limit: Limit,
}

impl Default for Keep {
    fn default() -> Keep {
        Keep {
            written: "off".to_owned(),
            limit: Limit::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Off,
    /// A duration; a year is 12 months.
    Months(u32),
    /// Bytes on disk of all ClickHouse data that stays (`disk::table_bytes`).
    Size(u64),
}

/// The next removal: `month` goes in the first round at or after `at_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Removal {
    pub month: Month,
    pub at_ms: i64,
}

/// What `keep` asks of the record at a time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The first month that stays once every month that goes is gone; small months before it stay too. `None` with
    /// `off`, and with a size while the record holds no month.
    pub first_kept: Option<Month>,
    /// `None` when no month goes and no date is known.
    pub next: Option<Removal>,
    /// The month of `next` goes now, so a round announces it. Else `next` is the day on which the duration will have
    /// passed.
    pub asked: bool,
    /// With a size: the bytes by which the data stays above it once every month that goes is gone, also from the
    /// locators, by estimate. A person must act.
    pub above: Option<u64>,
    /// With a size, and the data above it: the bytes of the locators beyond the events of the record, the rows of removed
    /// months. They go with the rebuild of the locators and not with a month, so for the months and for `above` they are
    /// gone already. `None` under a disk guard, which holds the rebuild back: there they count as data.
    pub waiting: Option<u64>,
    /// Why no month goes: the bytes of the newest months, which never go, when they alone are above the size.
    pub newest_bytes: Option<u64>,
}

/// What a round came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Round {
    /// Another process runs one.
    Taken,
    /// The announced month is due and stays for now, because the statistics do not hold all of it yet: the tables that
    /// wait for their rebuild or for an insert day, or none of them when a day of the day job or a rebuild runs now.
    Waits(Vec<&'static str>),
    Done(Done),
}

/// What a round did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Done {
    /// The `prune_log` ids of the actions that had stopped in the middle and that the round finished first.
    pub finished: Vec<u64>,
    pub removed: Option<(Month, Kept)>,
    /// The tables that never count all of the removed month: under a disk guard it went before they were built, or had
    /// each insert day.
    pub not_counted_by: Vec<&'static str>,
    /// The plan after the removal; its `next` is announced when it is `asked`.
    pub plan: Plan,
}

/// The first month that `keep` keeps at `now` and the next removal; it changes nothing. A duration below 3 months is
/// refused (exit 2).
pub async fn plan(job: Job<'_>, keep: &Keep, now: SystemTime) -> Result<Plan, Error> {
    read(job, &Session::open(job).await?, keep, now).await
}

/// The months that stay at a time, for the bottom of history (`Keep::bottom`).
#[derive(Clone, Copy, Debug)]
pub struct Stays {
    /// `Record::end` and `Record::newest`.
    end: u32,
    newest: u32,
    /// The month after the newest one that a round removed or announced; 0 with none.
    after: u32,
}

impl Stays {
    /// By the calendar alone, for a file with no record beside it: that of a record that grows, with no removal.
    pub fn by_calendar(now: SystemTime) -> Stays {
        let end = running(now);
        let newest = end.saturating_sub(NEWEST - 1);
        Stays {
            end,
            newest,
            after: 0,
        }
    }

    /// By the rows of the record, so a removal that brought the data below a size changes nothing. With `off` the
    /// removals still count: no removed month comes back.
    async fn read(
        store: &Store,
        keep: &Keep,
        now: SystemTime,
    ) -> Result<Stays, bigbrotr_store::Error> {
        const SQL: &str = "SELECT max(arrayMax(JSONExtract(arg, 'Array(UInt32)'))) FROM prune_log WHERE what = 'keep'";
        let stays = match keep.limit {
            Limit::Months(_) => {
                let Record { end, newest, .. } = Record::read(store, now).await?;
                Stays {
                    end,
                    newest,
                    after: 0,
                }
            }
            Limit::Off | Limit::Size(_) => Stays::by_calendar(now),
        };
        let removed: Vec<u32> = select(store, SQL, &[]).await?;
        let removed = removed.into_iter().filter(|&m| m > 0).map(number);
        let announced = if keep.limit == Limit::Off {
            None
        } else {
            let args = job::stored_args(store, JOB).await?;
            near(announcement_of(args), now).map(|(m, _)| m)
        };
        let after = removed.chain(announced).map(|m| m + 1).max().unwrap_or(0);
        Ok(Stays { after, ..stays })
    }
}

impl Keep {
    /// The first second that history asks with a `since` at the second `since` (docs/spec/collect.md#history-asks): the
    /// later of that and the start of the first month that stays. The plan of collect, the row of `config_log` that every
    /// coverage reads, and `config check` take it from here.
    pub fn bottom(&self, since: u64, stays: Stays) -> u64 {
        let kept = match self.limit {
            Limit::Months(n) => first_kept(stays.end, stays.newest, n),
            Limit::Off | Limit::Size(_) => 0,
        };
        match kept.max(stays.after) {
            0 => since,
            first => start_s(first.max(EPOCH)).max(since),
        }
    }
}

/// `Keep::bottom` for the record of `store` at `now`.
pub async fn bottom(
    store: &Store,
    since: u64,
    keep: &Keep,
    now: SystemTime,
) -> Result<u64, bigbrotr_store::Error> {
    Ok(keep.bottom(since, Stays::read(store, keep, now).await?))
}

/// The first month that a duration of `n` months keeps.
fn first_kept(end: u32, newest: u32, n: u32) -> u32 {
    end.saturating_sub(n).min(newest)
}

/// The round of a day. `now` is the time at which it was due, so the round of the next day finds the 24 h of its
/// announcement over. It finishes a prune that stopped in the middle, removes the announced month when its time has
/// come and `keep` still asks for it, and announces the next one, or takes the announcement back. After an error the
/// announcement stands, and the next round tries again.
pub async fn round(job: Job<'_>, keep: &Keep, now: SystemTime) -> Result<Round, Error> {
    let session = Session::open(job).await?;
    if !session.try_lock(JOB).await? {
        return Ok(Round::Taken);
    }
    let finished = prune::finish_running(job.store).await?;
    let announced = announcement(&session).await?;
    if announced.is_some_and(|next| next.keep != keep.written) {
        let plan = read(job, &session, keep, now).await?;
        announce(&session, keep, &plan).await?;
    }
    // A plan reads the whole record, and a month that waits is asked for again each minute: what it waits for comes first.
    let announced = near(announcement(&session).await?, now);
    let held = if announced.is_some_and(|(_, at_ms)| at_ms <= unix_ms(now)) {
        may_drop(job).await?;
        // With the lock no day of the day job and no rebuild changes the rows that the removal copies.
        let own = statistics::try_alone(job.store).await?;
        let lacking = statistics::lacking(job.store, now).await?;
        let alone = match own {
            Some(own) if lacking.is_empty() || stand_still(job, now, &lacking).await? => Some(own),
            Some(own) => {
                own.release().await?;
                None
            }
            None => statistics::beside(job.store, job.disk_free_min).await?,
        };
        let Some(alone) = alone else {
            session.unlock(JOB).await?;
            return Ok(Round::Waits(lacking));
        };
        Some((alone, lacking))
    } else {
        None
    };
    let mut plan = read(job, &session, keep, now).await?;
    let (mut removed, mut not_counted_by) = (None, Vec::new());
    if let Some((alone, lacking)) = held {
        if let Some(month) = plan.due(now) {
            removed = Some((month, prune::keep(job.store, month).await?));
            not_counted_by = lacking;
            end(&session).await?;
            plan = read(job, &session, keep, now).await?;
        }
        alone.release().await?;
    }
    announce(&session, keep, &plan).await?;
    session.unlock(JOB).await?;
    Ok(Round::Done(Done {
        finished,
        removed,
        not_counted_by,
        plan,
    }))
}

impl Plan {
    /// The month that a round at `now` removes. A month that this plan announces has its time 24 h after `now`.
    fn due(&self, now: SystemTime) -> Option<Month> {
        self.next
            .filter(|next| self.asked && next.at_ms <= unix_ms(now))
            .map(|next| next.month)
    }
}

/// Whether the tables `lacking` get nothing more until a removal frees space: a disk guard holds a rebuild back, and the day
/// job too once its next run does not fit (docs/spec/flow.md#days). A day that failed holds no month there: it can fail each
/// time, and the next guard stops live.
async fn stand_still(job: Job<'_>, now: SystemTime, lacking: &[&str]) -> Result<bool, Error> {
    if !governor::disk_guarded(job.store, job.disk_free_min).await? {
        return Ok(false);
    }
    let days_come = statistics::days_go_on(job.store).await?
        && day::brings(job, now, lacking).await?
        && day::no_room(job).await?.is_none();
    Ok(!days_come)
}

/// Waits for the go-ahead of the governor, but not while a disk guard holds it back: a drop of whole partitions is the
/// way out of a full disk (docs/spec/flow.md#disk).
async fn may_drop(job: Job<'_>) -> Result<(), Error> {
    while governor::go_ahead(job.store, job.disk_free_min).await != Bulk::MayStart
        && !governor::disk_guarded(job.store, job.disk_free_min).await?
    {
        tokio::time::sleep(POLL).await;
    }
    Ok(())
}

async fn read(
    job: Job<'_>,
    session: &Session,
    keep: &Keep,
    now: SystemTime,
) -> Result<Plan, Error> {
    let (go, plan) = match keep.limit {
        Limit::Off => return Ok(Plan::default()),
        Limit::Months(n) if n < NEWEST => {
            return Err(Error::Store(bigbrotr_store::Error::PruneRefused {
                reason: format!(
                    "keep = \"{}\" is below {NEWEST} months, and the {NEWEST} newest months are never removed",
                    keep.written
                ),
                fix: format!("keep = \"{NEWEST} months\" or longer"),
            }));
        }
        Limit::Months(n) => by_duration(job, &Record::read(job.store, now).await?, n, now).await?,
        Limit::Size(size) => by_size(job, &Record::read(job.store, now).await?, size).await?,
    };
    let Some(&first) = go.first() else {
        return Ok(plan);
    };
    let announced = near(announcement(session).await?, now);
    let next = match announced.filter(|(m, _)| go.contains(m)) {
        Some((m, at_ms)) => Removal {
            month: month(m)?,
            at_ms,
        },
        None => Removal {
            month: month(first)?,
            at_ms: unix_ms(now).saturating_add(DAY_MS),
        },
    };
    Ok(Plan {
        next: Some(next),
        asked: true,
        ..plan
    })
}

/// The months of the record at a time.
struct Record {
    /// Those that hold an event, oldest first. The two overflow partitions are no months.
    held: Vec<u32>,
    /// The first of the months that never go: the 3 newest of the calendar, and the 3 newest of the record.
    newest: u32,
    /// The month that a duration counts back from: the running one, or the one after the newest month of the record when
    /// the clock is later than that. A record that no longer grows keeps what it has, and a clock that is years ahead
    /// does not empty it.
    end: u32,
    /// `disk::table_bytes`: a run that fills its tables now takes no month away.
    bytes: u64,
    /// The bytes on disk of the months that never go.
    newest_bytes: u64,
}

impl Record {
    async fn read(store: &Store, now: SystemTime) -> Result<Record, bigbrotr_store::Error> {
        let partitions = disk::partitions(store).await?;
        let mut held: Vec<u32> = partitions
            .iter()
            .filter(|p| p.table == "events")
            .filter_map(|p| p.partition.parse().ok())
            .map(number)
            .filter(|m| (FIRST..END).contains(m))
            .collect();
        held.sort_unstable();
        let reached = reached(store, &held).await?;
        let running = running(now);
        let calendar = running.saturating_sub(NEWEST - 1);
        // With no month that the record reached, none goes.
        let newest = match reached.last().or(held.first()) {
            Some(&third) => third.min(calendar),
            None => calendar,
        };
        let end = reached.first().map_or(running, |&m| running.min(m + 1));
        Ok(Record {
            held,
            newest,
            end,
            bytes: disk::table_bytes(&partitions),
            newest_bytes: (prune::month_bytes(store).await?.into_iter())
                .filter(|(m, _)| number(m.value()) >= newest)
                .map(|(_, bytes)| bytes)
                .sum(),
        })
    }
}

/// The months that go by a duration, the first one in front, and the plan without them. A month of the history goes when
/// all of it is older than the duration, however little it holds, the oldest first. One that came back, or that holds
/// only what history asks below its bottom (docs/spec/collect.md#present-state), goes only when none of these is left,
/// the largest first, and not while it is small: such events arrive at any time, so the removals would never end.
async fn by_duration(
    job: Job<'_>,
    record: &Record,
    n: u32,
    now: SystemTime,
) -> Result<(Vec<u32>, Plan), Error> {
    let first_kept = first_kept(record.end, record.newest, n);
    let (old, kept): (Vec<u32>, Vec<u32>) = record.held.iter().partition(|&&m| m < first_kept);
    let mut plan = Plan {
        first_kept: Some(month(first_kept.max(EPOCH))?),
        ..Plan::default()
    };
    if !old.is_empty() {
        let removed = run::removed(job, FROM_EVENTS).await?;
        let goes = goes(job.store, &old).await?;
        let is_back = |m| removed.iter().any(|&(value, _)| number(value) == m);
        let due = goes.iter().filter(|&(&m, of)| of.is_history && !is_back(m));
        let due: Vec<u32> = due.map(|(&m, _)| m).collect();
        if !due.is_empty() {
            return Ok((due, plan));
        }
        let mut large = large(&goes, record.newest_bytes);
        if !large.is_empty() {
            large.sort_unstable_by_key(|(_, of)| std::cmp::Reverse(of.bytes));
            return Ok((large.into_iter().map(|(m, _)| m).collect(), plan));
        }
    }
    plan.next = kept
        .first()
        .and_then(|&oldest| falls_out(oldest, n))
        .filter(|next| next.at_ms > unix_ms(now));
    Ok((Vec::new(), plan))
}

/// The months that go by a size, the first one in front, and the plan without them: the oldest first until the rest
/// fits, and none while the newest ones alone do not fit. A small month frees nothing that counts, so it stays, whether a
/// round removed it before or not: with these months first, one a day, the disk fills before a month goes that frees
/// space. A month takes its rows out of the locators too, with the rebuild that its removal queues.
async fn by_size(job: Job<'_>, record: &Record, size: u64) -> Result<(Vec<u32>, Plan), Error> {
    let newest = record.newest_bytes;
    let locators = Locators::read(job).await?;
    // Under a disk guard no rebuild starts (docs/spec/flow.md#disk): with these bytes as gone no month would go, and the
    // guard would stay.
    let waiting =
        if locators.dead > 0 && governor::disk_guarded(job.store, job.disk_free_min).await? {
            0
        } else {
            locators.dead
        };
    let mut left = record.bytes.saturating_sub(waiting);
    let mut go = Vec::new();
    if left > size && newest <= size {
        let old = record.held.iter().copied().filter(|&m| m < record.newest);
        let goes = goes(job.store, &old.collect::<Vec<_>>()).await?;
        for (m, of) in large(&goes, newest) {
            if left <= size {
                break;
            }
            go.push(m);
            left = (left.saturating_sub(of.bytes)).saturating_sub(locators.of(of.events));
        }
    }
    let first_kept = record.held.iter().find(|&m| go.last() < Some(m));
    let plan = Plan {
        first_kept: first_kept.map(|&m| month(m)).transpose()?,
        above: (left > size).then(|| left - size),
        waiting: (record.bytes > size && waiting > 0).then_some(waiting),
        newest_bytes: (newest > size).then_some(newest),
        ..Plan::default()
    };
    Ok((go, plan))
}

/// The locators that a removal queues for a rebuild, beside the events of the record (docs/spec/data.md#locators).
/// `by_arrival` is none of them: it keeps the rows of a removed month.
struct Locators {
    /// The rows of `events`.
    events: u64,
    /// The bytes for the events of the record.
    live: u64,
    /// The bytes for events that it no longer holds: a removed month stays in a locator until its rebuild.
    dead: u64,
}

impl Locators {
    async fn read(job: Job<'_>) -> Result<Locators, Error> {
        const SQL: &str = "SELECT table, rows, bytes_on_disk FROM system.parts \
                           WHERE active AND database = currentDatabase() AND has({tables:Array(String)}, table)";
        let names = LOCATORS.map(Locator::as_str);
        let tables = [&names[..], &["events"]].concat();
        let parts: Vec<(String, u64, u64)> =
            run::read(job, SQL, &[("tables", tables.into())], "keep").await?;
        let mut events = 0;
        let mut held = names.map(|name| (name, 0, 0));
        for (table, rows, bytes) in parts {
            if let Some(locator) = held.iter_mut().find(|l| l.0 == table) {
                locator.1 += rows;
                locator.2 += bytes;
            } else {
                events += rows;
            }
        }
        // Each locator but `tags` has one row per event, so its rows above those of `events` are dead. `tags` has any
        // number of rows per event, so it counts as the one of the others with the most dead rows.
        let tags = Locator::Tags.as_str();
        let most = held.iter().filter(|l| l.0 != tags).map(|l| l.1).max();
        let (mut live, mut dead) = (0, 0);
        for (name, rows, bytes) in held {
            let rows = if name == tags {
                most.unwrap_or(0)
            } else {
                rows
            };
            let of_events = part(bytes, events, rows.max(events));
            live += of_events;
            dead += bytes - of_events;
        }
        Ok(Locators { events, live, dead })
    }

    /// The bytes that the rebuild frees after a removal of `rows` events: their part of all.
    fn of(&self, rows: u64) -> u64 {
        part(self.live, rows, self.events)
    }
}

/// `bytes` × `n` / `of`, for an `n` of at most `of`.
fn part(bytes: u64, n: u64, of: u64) -> u64 {
    let part = u128::from(bytes) * u128::from(n) / u128::from(of.max(1));
    u64::try_from(part).unwrap_or(bytes)
}

/// What a removal takes of each of `months`, by number. A month of which nothing goes is not there.
async fn goes(store: &Store, months: &[u32]) -> Result<BTreeMap<u32, Goes>, Error> {
    let months: Vec<Month> = (months.iter())
        .map(|&m| month(m))
        .collect::<Result<_, _>>()?;
    let goes = prune::goes(store, &months).await?;
    Ok((goes.into_iter())
        .map(|(m, of)| (number(m.value()), of))
        .collect())
}

/// The months of `goes` whose bytes are not small beside those of the newest ones, oldest first.
fn large(goes: &BTreeMap<u32, Goes>, newest: u64) -> Vec<(u32, Goes)> {
    let large = |(_, of): &(&u32, &Goes)| of.bytes >= newest / SMALL;
    (goes.iter().filter(large))
        .map(|(&m, &of)| (m, of))
        .collect()
}

/// The newest months of the record, newest first, at most 3, by what arrived: a month counts when an event of it came in
/// that month or later. Anyone can write an event with a date in the future; alone in its month it moves nothing.
async fn reached(store: &Store, held: &[u32]) -> Result<Vec<u32>, bigbrotr_store::Error> {
    const SQL: &str = "SELECT ins FROM events \
                       WHERE created_at >= {from:UInt64} AND created_at < {to:UInt64} AND ins >= {day:UInt16} LIMIT 1";
    let mut reached = Vec::new();
    for &m in held.iter().rev() {
        let (from, to) = (start_s(m), start_s(m + 1));
        let params = [
            ("from", from.into()),
            ("to", to.into()),
            ("day", (from / 86_400).into()),
        ];
        let arrived: Vec<u16> = select(store, SQL, &params).await?;
        if !arrived.is_empty() {
            reached.push(m);
        }
        if reached.len() == 3 {
            break;
        }
    }
    Ok(reached)
}

/// The end of the 24 h that `oldest` is announced for from the day on which all of it is older than `n` months; `None`
/// past the last month of the calendar.
fn falls_out(oldest: u32, n: u32) -> Option<Removal> {
    let first = month(oldest.saturating_add(n).saturating_add(1)).ok()?;
    let start_ms = i64::try_from(first.start_s().saturating_mul(1_000)).ok()?;
    Some(Removal {
        month: month(oldest).ok()?,
        at_ms: start_ms.saturating_add(DAY_MS),
    })
}

/// The number of the month of a partition value, `YYYYMM`; 0 and 1, the overflow partitions, give one of the year 0.
fn number(value: u32) -> u32 {
    (value / 100 * 12 + value % 100).saturating_sub(1)
}

/// The first second of a month; one after the year 9999 has none that comes.
fn start_s(number: u32) -> u64 {
    month(number).map_or(u64::MAX, |m| m.start_s())
}

fn month(number: u32) -> Result<Month, Error> {
    let (year, month) = (number / 12, number % 12 + 1);
    Month::parse(&format!("{year:04}-{month:02}")).map_err(|_| Error::NoMonth {
        month: year.saturating_mul(100).saturating_add(month),
    })
}

/// The month of `now`, UTC; before 1970, and past the year 9999, the nearest one.
fn running(now: SystemTime) -> u32 {
    let s = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let begun = |m: &u32| month(*m).is_ok_and(|m| m.start_s() <= s);
    (EPOCH..10_000 * 12)
        .take_while(begun)
        .last()
        .unwrap_or(EPOCH)
}

/// The announcement in the job row. `None` with none, and with one that this build cannot read.
pub async fn announcement(session: &Session) -> Result<Option<KeepNext>, Error> {
    let args = job::queued_args(&session.pg, JOB)
        .await
        .map_err(Error::Store)?;
    Ok(announcement_of(args))
}

/// The announced month, as a partition value of the record.
pub(crate) async fn goes_next(session: &Session) -> Result<Option<u32>, Error> {
    let next = announcement(session).await?;
    let month = next.and_then(|next| Month::parse(&next.month).ok());
    Ok(month.map(|month| month.value()))
}

fn announcement_of(args: Option<serde_json::Value>) -> Option<KeepNext> {
    args.and_then(|args| serde_json::from_value(args).ok())
}

/// The announced month and its time. `None` with no announcement, and with one whose time is not near `now`: more than
/// 24 h ahead (the clock was set back) or long past (`LATE_MS`).
fn near(announced: Option<KeepNext>, now: SystemTime) -> Option<(u32, i64)> {
    let now = unix_ms(now);
    let near = now.saturating_sub(LATE_MS)..=now.saturating_add(DAY_MS);
    let next = announced.filter(|a| near.contains(&a.at_ms))?;
    let month = Month::parse(&next.month).ok()?;
    Some((number(month.value()), next.at_ms))
}

/// The rows of `sql`, which waits for no go-ahead.
async fn select<T: RowOwned + RowRead>(
    store: &Store,
    sql: &str,
    params: run::Params<'_>,
) -> Result<Vec<T>, bigbrotr_store::Error> {
    let query = run::open(store, sql, params, "keep")?;
    let rows = query.fetch_all().await;
    rows.map_err(|source| bigbrotr_store::Error::ClickHouse {
        at: "read the months of keep".to_owned(),
        source,
    })
}

/// Writes the announcement that `plan` asks for in place of the one before, or takes that one back.
async fn announce(session: &Session, keep: &Keep, plan: &Plan) -> Result<(), Error> {
    let at = "write the announcement of keep";
    let Some(next) = plan.next.filter(|_| plan.asked) else {
        session
            .pg
            .execute(
                "DELETE FROM job WHERE name = $1 AND state = 'queued'",
                &[&JOB],
            )
            .await
            .map_err(pg_failed(at))?;
        return Ok(());
    };
    let args = serde_json::to_string(&KeepNext {
        month: next.month.to_string(),
        at_ms: next.at_ms,
        keep: keep.written.clone(),
    })
    .map_err(Error::Json)?;
    session
        .pg
        .execute(
            "INSERT INTO job (name, args, state) VALUES ($1, $2::text::jsonb, 'queued') \
             ON CONFLICT (name) WHERE state = 'queued' DO UPDATE SET args = excluded.args",
            &[&JOB, &args],
        )
        .await
        .map_err(pg_failed(at))?;
    Ok(())
}

/// The announced month is gone.
async fn end(session: &Session) -> Result<(), Error> {
    session
        .pg
        .execute(
            "UPDATE job SET state = 'done', started = $2, ended = $2 WHERE name = $1 AND state = 'queued'",
            &[&JOB, &clock::now()],
        )
        .await
        .map_err(pg_failed("end the announcement of keep"))?;
    Ok(())
}
