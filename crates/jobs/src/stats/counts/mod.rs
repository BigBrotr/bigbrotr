//! The counts: the numbers that the statistics show. One act makes them all. It reads each event whose relays changed
//! once, with its relays before and now (`counts_touched.sql`, `counts_changed.sql`), and every result takes the old
//! part of the event away and adds the new one. A night does that for one insert day, and takes out what a removal took
//! meanwhile. Once a week it does it for a whole month with nothing before, after it took away all that the results say of
//! that month: what is then not zero was wrong, and is mended. Before the first night, the open day is counted as it
//! stands, again and again, and nothing of such a count is a base for the next one.
//!
//! The rows of a count have a number of their own, and count from the moment when `counted` names it. So a count that
//! stops at any place leaves rows that nobody reads, and the next run starts it again under another number. A sum of the
//! numbers up to a day is the state of that day: each day for some months, and then the end of each month.
//!
//! A new result is a table in `0001_record.sql`, a file of its name in `sql/` and a line in `RESULTS`. An id and a pubkey can end
//! with a zero, which the engine drops where a `FixedString` becomes a `String`, also in `toString`, in a join and in `IN (SELECT`:
//! compare two of the same type.

#[cfg(test)]
mod tests;

use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::keep::Rule;
use bigbrotr_core::policy::{EPHEMERAL, STANDING};
use bigbrotr_core::time::{Date, Partition};
use bigbrotr_core::{KindRuns, clock};
use bigbrotr_store::partition::OF_STANDING;
use bigbrotr_store::{Store, door};
use clickhouse::Row;
use serde::Deserialize;
use serde_json::Value;

use super::day::last_closed;
use super::run::{Job, Session, failed, open, read, statement};
use super::sql;
use crate::Error;

/// What a result is made from, and so how a count makes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    /// The relays of the touched events, before and now (`changed`).
    Relays,
    /// The events themselves. What one said goes with it, so a month from which a removal took one is counted again.
    Events,
    /// As `Events`, of the receipts of zaps alone: none stays when its month is removed whole.
    Receipts,
    /// The days of each pubkey of which one changed (`pubkeys_changed`).
    Pubkeys,
    /// What the record says now, of the last 30 days or of the newest lists: the whole state each time, less what was said
    /// before. One with days in its key is made with a month from nothing for each day of it, too: what came later than 30 days
    /// after is in it from then on.
    State,
    /// As `State`, of the last full month. Once the rule of what is kept took some of that month, its numbers stay as they are:
    /// those of what is left would be taken for those of the month.
    FullMonth,
}

impl From {
    /// It is made whole each time, so it has nothing to mend.
    pub fn is_made_whole(self) -> bool {
        matches!(self, From::State | From::FullMonth)
    }
}

/// Each result with its sums: every other column is its key. In the order in which a count makes them.
pub const RESULTS: &[(&str, &[&str], From)] = &[
    ("copies_per_event", &["events"], From::Relays),
    ("relay_day", &["events", "held"], From::Relays),
    (
        "relay_kind_month",
        &["events", "held", "open"],
        From::Relays,
    ),
    ("events_in_common", &["events"], From::Relays),
    ("relay_others_month", &["events"], From::Relays),
    ("delay_day", &["events"], From::Relays),
    ("first_relay_day", &["events"], From::Relays),
    ("kind_hour", &["events", "bytes"], From::Events),
    ("facet_month", &["events"], From::Events),
    ("tag_month", &["events", "tags"], From::Events),
    ("pubkey_day", &["events"], From::Events),
    ("zap_day", &["receipts", "msat"], From::Receipts),
    ("zap_pubkey_month", &["receipts", "msat"], From::Receipts),
    ("pubkey_volume", &["pubkeys", "events"], From::Pubkeys),
    ("pubkey_cohort", &["pubkeys"], From::Pubkeys),
    ("pubkey_life", &["pubkeys"], From::Pubkeys),
    ("pubkeys_30_days", &["pubkeys", "events"], From::State),
    (
        "tag_30_days",
        &["events", "pubkeys", "tag_values"],
        From::State,
    ),
    ("tag_value_30_days", &["events", "pubkeys"], From::State),
    (
        "cited_day",
        &[
            "pubkeys",
            "replies",
            "reactions",
            "reposts",
            "quotes",
            "zaps",
        ],
        From::State,
    ),
    ("lost_30_days", &["copies"], From::State),
    ("deletion_day", &["copies", "held"], From::State),
    ("pubkey_followers", &["pubkeys", "follows"], From::State),
    ("relay_lists", &["pubkeys", "writes"], From::State),
    ("events_on_lists", &["events", "found"], From::State),
    ("group_month", &["events", "alone"], From::FullMonth),
    ("copies_apart", &["events"], From::FullMonth),
    ("relays_for_most", &["events"], From::FullMonth),
];

fn of(from: From) -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    let results = RESULTS.iter().filter(move |(.., its)| *its == from);
    results.map(|(table, sums, _)| (*table, *sums))
}

const LOCK: &str = "counts";
const WORKING: [&str; 5] = [
    "touched",
    "changed",
    "pubkeys_changed",
    "sampled",
    "relays_left",
];
/// Every so many days a month is counted from nothing.
const MONTH_EVERY: u16 = 7;
/// So many days after its end, the days of a month have one number, that of its last day.
const DAYS_KEPT: u16 = 90;
/// The rows of `pubkey_day` of which the pubkeys are counted at once: about 1 GB of memory.
const PUBKEY_DAYS: u64 = 7_000_000;
/// After so many places of the relays with most events, the events that are left are written again, so that the next places read only these.
const PLACES: u32 = 16;
const HOUR: u64 = 3_600;
/// The last one in which a time of 32 bits lies; it has all later times too.
const LAST_HOUR: u64 = 1_193_046 * HOUR;
/// After a count of the open day the next one waits so many times as long as it took: on any machine these counts take a tenth of
/// one job at most,
const OPEN_RESTS: u64 = 10;
/// and at least so many seconds.
const OPEN_EVERY: u64 = 60;
/// The question where the counts stand.
const LAST: &str = "counts_last";

/// How much a count takes at once, and of how much it takes a sample.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The rows of `touched` in one slice.
    pub slice: u64,
    /// The sets of relays are counted on all events when the last full month and the last 30 days have at most so many:
    /// with 2 threads and 4 GB, 12 M events took 2.3 GiB and 2.5 minutes, 24 M 2.3 GiB and 5 minutes, 47 M 2.7 GiB and 12 minutes;
    pub whole: u64,
    /// ...and else on one in so many.
    pub sample: u8,
    /// Relays with fewer events in common in a month are no mirrors.
    pub mirror: u64,
}

impl Limits {
    /// Of a machine that can take `rows` at once; 2 M of them are about 1 GB of memory.
    pub fn of(rows: u64) -> Limits {
        Limits {
            slice: rows.min(2_000_000),
            whole: 40_000_000,
            sample: 16,
            mirror: 10_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// All up to this insert day, which is still open: no day was ever closed.
    Open(u16),
    /// What changed on this insert day.
    Night(u16),
    /// This month of `created_at`, a partition value, from nothing.
    Month(u32),
    /// No new day: the numbers of the month that ends with this insert day become one.
    Fold(u16),
}

type Wrong = Vec<(String, u64)>;

/// What a count did.
#[derive(Debug)]
pub struct Done {
    pub count: Count,
    /// Of a month: each result with the number of its rows that were wrong, and are mended now.
    pub wrong: Wrong,
    /// The months in which the results do not agree with each other: rows were lost, or came twice. The next count of such a
    /// month from nothing mends it.
    pub disagree: Vec<u32>,
}

/// The newest row of `counted`, and what is known of the ones before.
#[derive(Clone, Debug, Default, PartialEq, Eq, Row, Deserialize)]
struct Last {
    number: u32,
    day: u16,
    map: u32,
    removal: u64,
    first_day: u16,
    sample: u8,
    /// Of the last month that was counted from nothing.
    month_day: Option<u16>,
    month: Option<u32>,
    numbers: Vec<u32>,
    /// It is of an open day, up to this second, and it ended at that one.
    is_open: bool,
    until: u64,
    ended: u64,
}

/// What the rule of what is kept took of one month since the month was last counted from nothing: of `kinds`, from `since` to
/// before `until`. Nobody can count that again, so its numbers stand as they are.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
struct Taken {
    month: u32,
    since: u64,
    until: u64,
    kinds: KindRuns,
    /// All of the month but the kinds that no age takes.
    is_whole: bool,
}

impl Taken {
    /// Whether `rule` would take some of it again, so that it does not come in any more. The ephemeral kinds say nothing of
    /// that: no rule keeps them that does not name them.
    fn is_out(&self, rule: &Rule) -> bool {
        let kept = KindRuns::all().within(rule.kinds().kept());
        let ephemeral = KindRuns::all().within([EPHEMERAL].into_iter());
        let ages = !self
            .kinds
            .without(&STANDING.into_iter().collect())
            .is_empty();
        !self.kinds.without(&kept).without(&ephemeral).is_empty()
            || ages && self.since < rule.events_from()
    }
}

/// `all`, by their times, as the text of an array for the statements: what touches, and is of the same kinds, is one.
fn as_text(all: &[Taken]) -> String {
    let mut runs: Vec<(u64, u64, &KindRuns)> = Vec::new();
    for taken in all {
        let before = runs.iter_mut();
        match before
            .rev()
            .find(|run| *run.2 == taken.kinds && run.1 == taken.since)
        {
            Some(run) => run.1 = taken.until,
            None => runs.push((taken.since, taken.until, &taken.kinds)),
        }
    }
    let run = |(since, until, kinds): &(u64, u64, &KindRuns)| {
        let kinds = kinds.runs().iter().map(|[a, b]| format!("({a},{b})"));
        format!(
            "({since},{until},[{}])",
            kinds.collect::<Vec<_>>().join(",")
        )
    };
    format!("[{}]", runs.iter().map(run).collect::<Vec<_>>().join(","))
}

/// The numbers of a month of days, and its last day.
#[derive(Clone, Debug, Row, Deserialize)]
struct Old {
    numbers: Vec<u32>,
    day: u16,
}

/// The numbers of a table that do not count.
#[derive(Debug, Row, Deserialize)]
struct Left {
    table: String,
    numbers: Vec<u32>,
}

/// What the next count starts from.
#[derive(Clone, Debug, Default)]
struct Standing {
    /// `None`: no closed day is counted yet.
    last: Option<Last>,
    /// Then the count of the open day, if there is one,
    open: Option<Last>,
    /// whether it has rested,
    is_old: bool,
    /// and the first and the last insert day of the record.
    days: Option<(u16, u16)>,
    /// The last closed insert day.
    closed: Option<u16>,
    /// The last removal; `None`: one is at work, and a read could find half of it.
    removal: Option<u64>,
    /// The old numbers that can be one.
    old: Option<Old>,
    /// The months that the record or the results hold and that can be counted again, in order.
    months: Vec<u32>,
    /// The rule took them whole, so they are never counted from nothing. The profiles, lists and requests of such a month
    /// stay and go on each night; to count them alone from nothing, each result would need one more key column, for this
    /// case only.
    closed_months: Vec<u32>,
    /// It took a part of them: never counted from nothing either, and what comes in goes on.
    cut_months: Vec<u32>,
    /// It took some of them and is wider now, in order: what was taken can come in again, and the numbers hold it. So they
    /// are counted from nothing, once.
    opened: Vec<u32>,
    /// What the rule took of all these, which a night leaves as it was counted.
    taken: Vec<Taken>,
}

/// The count that is due: the next closed day, one at a time, because what was true on a day is not what is true some
/// days later; before the first one the open day, so that a new installation has numbers from its first minutes. With none,
/// the old numbers that can be one; then the newest month that a wider rule opened; then, a week after the last month, the
/// month after that one. No month while a removal waits for the next night, which would take its copies out of it a second
/// time.
fn due_count(s: &Standing) -> Option<Count> {
    let removal = s.removal?;
    let Some(last) = &s.last else {
        let (first, newest) = s.days?;
        return match s.closed {
            Some(closed) if first <= closed => Some(Count::Night(first)),
            _ => s.is_old.then_some(Count::Open(newest)),
        };
    };
    if last.day < s.closed? {
        return Some(Count::Night(last.day + 1));
    }
    if let Some(old) = &s.old {
        return Some(Count::Fold(old.day));
    }
    if last.removal != removal {
        return None;
    }
    if let Some(month) = s.opened.last() {
        return Some(Count::Month(*month));
    }
    if last.day < last.month_day.unwrap_or(last.first_day) + MONTH_EVERY {
        return None;
    }
    let after = s.months.iter().find(|m| Some(**m) > last.month);
    after.or(s.months.first()).copied().map(Count::Month)
}

/// A part of the touched events: those of a time, and of them one of `parts` equal parts by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slice {
    a: u64,
    b: u64,
    part: u64,
    parts: u64,
}

/// The slices of `hours`, each hour with its rows, in order: as many hours as have `most` rows together, and an hour that
/// has more in parts.
fn slices(hours: &[(u64, u64)], most: u64) -> Vec<Slice> {
    let mut slices: Vec<Slice> = Vec::new();
    let mut room = 0;
    for &(a, n) in hours {
        let b = if a < LAST_HOUR {
            a + HOUR - 1
        } else {
            u64::MAX
        };
        match slices.last_mut() {
            Some(last) if n <= room => {
                last.b = b;
                room -= n;
            }
            _ => {
                let parts = n.div_ceil(most).max(1);
                slices.extend((0..parts).map(|part| Slice { a, b, part, parts }));
                room = if parts == 1 { most - n } else { 0 };
            }
        }
    }
    slices
}

fn second_of(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The first insert day that the counts lack; 0 before the first closed day is counted, as a count of the open day is no
/// base for the next one.
pub async fn lacks(store: &Store) -> Result<u16, Error> {
    let last = open(store, sql::load(LAST)?, &[], LAST)?;
    let last: Option<Last> = last.fetch_all().await.map_err(failed(LAST))?.pop();
    let last = last.filter(|last| !last.is_open);
    Ok(last.map_or(0, |last| last.day.saturating_add(1)))
}

/// Whether `run` has work at `now`.
pub async fn due(job: Job<'_>, now: SystemTime) -> Result<bool, Error> {
    let session = Session::open(job).await?;
    Ok(due_count(&standing(job, &session, now).await?).is_some())
}

/// Makes the count that is due at `now`. `None`: there is none, another process counts,
/// or a removal went between, and the next run begins again.
pub async fn run(job: Job<'_>, now: SystemTime, limits: Limits) -> Result<Option<Done>, Error> {
    let session = Session::open(job).await?;
    if !session.try_lock(LOCK).await? {
        return Ok(None);
    }
    const DISAGREE: &str = "counts_disagree";
    let standing = standing(job, &session, now).await?;
    let mut done = None;
    if let Some(count) = due_count(&standing)
        && let Some(wrong) = one(job, &session, &standing, count, now, limits).await?
    {
        done = Some(Done {
            count,
            wrong,
            disagree: read(job, sql::load(DISAGREE)?, &[], DISAGREE).await?,
        });
    }
    session.unlock(LOCK).await?;
    Ok(done)
}

async fn standing(job: Job<'_>, session: &Session, now: SystemTime) -> Result<Standing, Error> {
    const OLD: &str = "counts_old";
    const TAKEN: &str = "counts_taken";
    let last: Option<Last> = read(job, sql::load(LAST)?, &[], LAST).await?.pop();
    let (open, last) = match last {
        Some(last) if last.is_open => (Some(last), None),
        last => (None, last),
    };
    let days = match last {
        Some(_) => None,
        None => {
            let sql =
                "SELECT min(insert_day), max(insert_day) FROM copy_changes HAVING count() > 0";
            read(job, sql, &[], "counts_first").await?.pop()
        }
    };
    let is_old = open.as_ref().is_none_or(|open| {
        let wait = OPEN_EVERY.max(OPEN_RESTS * open.ended.saturating_sub(open.until));
        second_of(now) >= open.ended + wait
    });
    let (rule, _) = door::rule(job.store).await?;
    let taken: Vec<Taken> = read(job, sql::load(TAKEN)?, &[], TAKEN).await?;
    // Also a month of which a result lost every row. The kinds with a partition of their own stand in their months.
    let sql = "SELECT DISTINCT toUInt32(partition) AS month FROM system.parts \
               WHERE database = currentDatabase() AND active AND table IN {tables:Array(String)} \
               AND month != {standing:UInt32} ORDER BY month";
    let tables = RESULTS.iter().map(|(table, ..)| *table);
    let tables: Vec<&str> = tables.chain(["copy_changes"]).collect();
    let params = [("tables", tables.into()), ("standing", OF_STANDING.into())];
    let mut months: Vec<u32> = read(job, sql, &params, "counts_months").await?;
    let mut months_of = |is: &dyn Fn(&[&Taken]) -> bool| -> Vec<u32> {
        let of = |month: &mut u32| {
            let taken: Vec<&Taken> = taken.iter().filter(|t| t.month == *month).collect();
            !taken.is_empty() && is(&taken)
        };
        months.extract_if(.., of).collect()
    };
    let is_out = |t: &&Taken| t.is_out(&rule);
    let closed_months = months_of(&|of| of.iter().any(|t| t.is_whole && is_out(t)));
    let cut_months = months_of(&|of| of.iter().any(is_out));
    let opened = months_of(&|_| true);
    let kept = [("days", DAYS_KEPT.into())];
    Ok(Standing {
        last,
        open,
        is_old,
        days,
        old: read(job, sql::load(OLD)?, &kept, OLD).await?.pop(),
        closed: last_closed(job.store, session, now)
            .await?
            .and_then(|day| u16::try_from(day).ok()),
        removal: door::last_taken(job.store).await?,
        months,
        closed_months,
        cut_months,
        opened,
        taken,
    })
}

/// Makes `count`, and says what it mended. `None`: a removal went between.
async fn one(
    job: Job<'_>,
    session: &Session,
    standing: &Standing,
    count: Count,
    now: SystemTime,
    limits: Limits,
) -> Result<Option<Wrong>, Error> {
    // Before the first count the results hold nothing, so no removal up to now has anything to take out of them.
    let last = standing.last.clone().unwrap_or_else(|| Last {
        number: standing.open.as_ref().map_or(0, |open| open.number),
        removal: standing.removal.unwrap_or_default(),
        ..Last::default()
    });
    let map = read::<u32>(
        job,
        "SELECT max(version) FROM relay_of_url",
        &[],
        "counts_map",
    )
    .await?;
    let map = map.into_iter().sum::<u32>();
    let number = u32::try_from(second_of(now))
        .unwrap_or(0)
        .max(last.number + 1);
    // From nothing: no insert day lies before `from`.
    let (day, from, map, month, time) = match count {
        Count::Open(day) => (day, 0, map, None, 0..=u64::MAX),
        Count::Night(day) => (day, day, map, None, 0..=u64::MAX),
        Count::Month(m) => {
            let month = Partition::new(m).ok_or(Error::NoMonth { month: m })?;
            (last.day, 0, last.map, Some(m), month.seconds())
        }
        Count::Fold(_) => (last.day, 0, last.map, None, 0..=0),
    };
    let (state, replaces, removal) = match (count, &standing.old) {
        (Count::Fold(end), Some(old)) => (end, old.numbers.clone(), last.removal),
        _ => {
            let open = standing.open.iter().map(|open| open.number).collect();
            (day, open, standing.removal.unwrap_or(last.removal))
        }
    };
    let until = match count {
        Count::Open(_) => second_of(now),
        _ => (u64::from(day) + 1) * 24 * HOUR,
    };
    let params: Vec<(&str, Value)> = vec![
        ("number", number.into()),
        ("day", day.into()),
        ("from", from.into()),
        ("map_before", last.map.into()),
        ("map", map.into()),
        ("removal_before", last.removal.into()),
        ("removal", removal.into()),
        ("state", state.into()),
        ("replaces", replaces.into()),
        ("stand", last.numbers.clone().into()),
        ("until", until.into()),
        ("closed", standing.closed_months.clone().into()),
        (
            "taken",
            as_text(if month.is_some() {
                &[]
            } else {
                &standing.taken
            })
            .into(),
        ),
        ("month", month.into()),
        ("a", (*time.start()).into()),
        ("b", (*time.end()).into()),
    ];
    let cut = match count {
        Count::Open(_) => Some(cut(job).await?),
        _ => None,
    };
    let run_sql = async |sql: &str, kind: &str, more: &[(&str, Value)]| {
        let of_all = params
            .iter()
            .filter(|(name, _)| more.iter().all(|(own, _)| own != name));
        let params: Vec<_> = more.iter().chain(of_all).cloned().collect();
        let sql = match &cut {
            Some(cut) if sql.contains("\nSETTINGS ") => format!("{sql}, {cut}"),
            Some(cut) => format!("{sql}\nSETTINGS {cut}"),
            None => sql.to_owned(),
        };
        statement(job, session, &sql, &params, kind).await
    };
    let run =
        async |file: &str, more: &[(&str, Value)]| run_sql(sql::load(file)?, file, more).await;
    let end = async |wrong: u64, sample: u8| {
        let row = [
            ("wrong", wrong.into()),
            ("sample", sample.into()),
            ("ended", clock::now_ms().into()),
        ];
        run("counts_end", &row).await
    };

    forget(job, session).await?;
    if let Count::Fold(_) = count {
        for (table, ..) in RESULTS {
            statement(job, session, &fold(table), &params, "counts_fold").await?;
        }
        end(0, last.sample).await?;
        return Ok(Some(Vec::new()));
    }
    run("counts_touched", &[]).await?;
    if month.is_some() {
        for (table, sums) in of(From::Relays) {
            let sql = minus(table, sums, "t.month = {month:UInt32}");
            statement(job, session, &sql, &params, "counts_minus").await?;
        }
    }
    const HOURS: &str = "counts_hours";
    let hours: Vec<(u64, u64)> = read(job, sql::load(HOURS)?, &params, HOURS).await?;
    for Slice { a, b, part, parts } in slices(&hours, limits.slice) {
        empty(job, session, "changed", number).await?;
        let slice = [
            ("a", a.into()),
            ("b", b.into()),
            ("part", part.into()),
            ("parts", parts.into()),
        ];
        run("counts_changed", &slice).await?;
        for (table, _) in of(From::Relays) {
            run(table, &[]).await?;
        }
    }
    const AGAIN: &str = "counts_again";
    // Of a month that was removed whole only the kinds that stay can be counted again, so only these are taken away.
    let stay = STANDING.map(|kind| kind.0);
    let what_stays = format!(
        "t.month = {{month:UInt32}} AND (t.month NOT IN {{closed:Array(UInt32)}} OR t.kind IN {stay:?})"
    );
    let taken_away = [
        (From::Events, what_stays.as_str()),
        (
            From::Receipts,
            "t.month = {month:UInt32} AND t.month NOT IN {closed:Array(UInt32)}",
        ),
    ];
    let again: Vec<u32> = match month {
        Some(month) => vec![month],
        None => {
            let mut again: Vec<u32> = read(job, sql::load(AGAIN)?, &params, AGAIN).await?;
            // What the rule took of one would leave its numbers, and one that a wider rule opened is counted whole soon.
            again.retain(|m| !standing.cut_months.contains(m) && !standing.opened.contains(m));
            again
        }
    };
    for &m in &again {
        let time = Partition::new(m)
            .ok_or(Error::NoMonth { month: m })?
            .seconds();
        let whole = [
            ("month", m.into()),
            ("from", 0.into()),
            ("a", (*time.start()).into()),
            ("b", (*time.end()).into()),
            ("again", Value::Array(Vec::new())),
        ];
        for (from, which) in taken_away {
            for (table, sums) in of(from) {
                run_sql(&minus(table, sums, which), "counts_minus", &whole).await?;
                run(table, &whole).await?;
            }
        }
    }
    if month.is_none() {
        for (table, _) in of(From::Events).chain(of(From::Receipts)) {
            run(table, &[("again", again.clone().into())]).await?;
        }
    }
    // A pubkey is of many months, and one that was removed is out of `pubkey_day` before the count that takes it away. So
    // with a month from nothing, and after a removal, all pubkeys are counted from nothing.
    let is_whole = month.is_some() || removal != last.removal;
    if is_whole {
        for (table, sums) in of(From::Pubkeys) {
            let sql = minus(table, sums, "true");
            run_sql(&sql, "counts_minus", &[]).await?;
        }
    }
    let rows: Vec<u64> = read(job, "SELECT count() FROM pubkey_day", &[], "counts_pubkeys").await?;
    let parts = rows.into_iter().sum::<u64>().div_ceil(PUBKEY_DAYS).max(1);
    for part in 0..parts {
        empty(job, session, "pubkeys_changed", number).await?;
        let part = [
            ("whole", is_whole.into()),
            ("part", part.into()),
            ("parts", parts.into()),
        ];
        run("pubkeys_changed", &part).await?;
        for (table, _) in of(From::Pubkeys) {
            run(table, &[]).await?;
        }
    }
    let (a, b) = match month {
        Some(_) => (*time.start(), *time.end()),
        None => {
            let first = u64::from(day.saturating_sub(29));
            (first * 24 * HOUR, (u64::from(day) + 1) * 24 * HOUR - 1)
        }
    };
    const EVENTS: &str = "counts_sample";
    let events: Vec<u64> = read(job, sql::load(EVENTS)?, &params, EVENTS).await?;
    let sample = match events.iter().sum::<u64>() <= limits.whole {
        true => 1,
        false => limits.sample,
    };
    run("sampled", &[("sample", sample.into())]).await?;
    let (relays, adds) = most_events(job, session, &params).await?;
    let least = [("mirror", limits.mirror.into())];
    let (mirrors, of_mirror) = mirrors(job, &[&params[..], &least].concat()).await?;
    let state = [
        ("a", a.into()),
        ("b", b.into()),
        ("relays", relays.into()),
        ("adds", adds.into()),
        ("mirrors", mirrors.into()),
        ("of", of_mirror.into()),
    ];
    let full = full_month(day);
    let is_left = month == Some(full) || standing.taken.iter().all(|t| t.month != full);
    for (table, _) in of(From::State).chain(of(From::FullMonth).filter(|_| is_left)) {
        run(table, &state).await?;
    }
    let mut wrong = Wrong::new();
    // What an opened month held was right when it was counted.
    if month.is_some_and(|month| !standing.opened.contains(&month)) {
        let lasting = RESULTS.iter().filter(|r| !r.2.is_made_whole());
        let left = lasting.map(|(table, sums, _)| left(table, sums));
        let sql = left.collect::<Vec<_>>().join(" UNION ALL ");
        wrong = read(job, &sql, &params, "counts_wrong").await?;
    }
    // What a removal took while the statements read the record can be in one part of them and not in the other.
    if door::last_taken(job.store).await? != standing.removal {
        return Ok(None);
    }
    let rows: u64 = wrong.iter().map(|(_, n)| n).sum();
    end(rows, sample).await?;
    statement(
        job,
        session,
        "DELETE FROM removed_copies WHERE removal <= {removal:UInt64}",
        &params,
        "counts_removed",
    )
    .await?;
    for table in WORKING {
        empty(job, session, table, number).await?;
    }
    Ok(Some(wrong))
}

/// The last month that is over at the end of `day`, as the statements have it.
fn full_month(day: u16) -> u32 {
    let next = Date::from_days(i64::from(day) + 1).month_start();
    let last = u64::try_from(next.days() - 1).unwrap_or(0);
    Partition::of(last * 24 * HOUR).value()
}

/// The online relay with the most events of the last full month, then each time the one that adds the most to those before it, and
/// what each adds. Once fewer than 1 in 1,000 events are left, these are of relay 0. Nearly each event can have relays of its
/// own, so these stay in the engine and one relay comes back at a time.
async fn most_events(
    job: Job<'_>,
    session: &Session,
    params: &[(&str, Value)],
) -> Result<(Vec<u32>, Vec<u64>), Error> {
    const LEFT: &str = "relays_left";
    const NEXT: &str = "relay_next";
    let (mut relays, mut adds) = (Vec::<u32>::new(), Vec::new());
    let mut all = None;
    let mut round = 0_u32;
    loop {
        let with = |had: &[u32]| {
            let own = [("round", round.into()), ("had", had.into())];
            [params, &own].concat()
        };
        statement(job, session, sql::load(LEFT)?, &with(&relays), LEFT).await?;
        for _ in 0..PLACES {
            let next: Vec<(u32, u64)> = read(job, sql::load(NEXT)?, &with(&relays), NEXT).await?;
            let [(_, left), (relay, most)] = next[..] else {
                return Ok((relays, adds));
            };
            let is_rest = left * 1_000 < *all.get_or_insert(left);
            let (relay, most) = if is_rest { (0, left) } else { (relay, most) };
            relays.push(relay);
            adds.push(most);
            if is_rest {
                return Ok((relays, adds));
            }
        }
        round += 1;
    }
}

/// Each relay that is a mirror of one with a lower number, and the lowest of them. A mirror of a mirror is one too: so the
/// question comes again with what is known, until it says nothing new.
async fn mirrors(job: Job<'_>, params: &[(&str, Value)]) -> Result<(Vec<u32>, Vec<u32>), Error> {
    const MIRRORS: &str = "mirrors";
    let mut known = (Vec::new(), Vec::new());
    loop {
        let (mirrors, of) = known.clone();
        let so_far = [("mirrors", mirrors.into()), ("of", of.into())];
        let params = [params, &so_far].concat();
        let found: Vec<(u32, u32)> = read(job, sql::load(MIRRORS)?, &params, MIRRORS).await?;
        let found = found.into_iter().unzip();
        if found == known {
            return Ok(known);
        }
        known = found;
    }
}

/// The setting of each statement of a count of the open day: the record as it stands now, for rows go on coming in. Without it a later
/// statement would see more of them, and a part would be above its whole. The engine gives each row of a table a number that
/// grows and that a merge keeps. The copies are cut first: the body of a copy is there before it.
async fn cut(job: Job<'_>) -> Result<String, Error> {
    let mut filters = Vec::new();
    for table in ["copy_changes", "events"] {
        let sql = "SELECT max(max_block_number) FROM system.parts \
                   WHERE database = currentDatabase() AND active AND table = {table:String}";
        let last: Vec<i64> = read(job, sql, &[("table", table.into())], "counts_cut").await?;
        let last = last.into_iter().sum::<i64>();
        filters.push(format!("'{table}': '_block_number <= {last}'"));
    }
    let filters = filters.join(", ");
    Ok(format!("additional_table_filters = {{{filters}}}"))
}

/// Deletes the rows that do not count: those of a count that stopped, and those that a fold replaced. A fold leaves them to
/// the next count, for a reader that saw the numbers of before.
async fn forget(job: Job<'_>, session: &Session) -> Result<(), Error> {
    let of_result = "WHERE number NOT IN (SELECT number FROM counted_now)";
    let results = RESULTS.iter().map(|(table, ..)| (*table, of_result));
    let left = results.chain(WORKING.map(|table| (table, "")));
    let left = left.map(|(table, which)| {
        format!("SELECT '{table}' AS table, groupUniqArray(number) AS numbers FROM {table} {which} HAVING notEmpty(numbers)")
    });
    let sql = left.collect::<Vec<_>>().join(" UNION ALL ");
    for Left { table, numbers } in read(job, &sql, &[], "counts_left").await? {
        if WORKING.contains(&table.as_str()) {
            for number in numbers {
                empty(job, session, &table, number).await?;
            }
            continue;
        }
        let delete = format!("DELETE FROM {table} WHERE number IN {{left:Array(UInt32)}}");
        let params = [("left", numbers.into())];
        statement(job, session, &delete, &params, "counts_forget").await?;
    }
    Ok(())
}

/// Takes the rows of a count out of a working table, and never those of another count: a statement whose sender is gone
/// can still run late.
async fn empty(job: Job<'_>, session: &Session, table: &str, number: u32) -> Result<(), Error> {
    let drop = format!("ALTER TABLE {table} DROP PARTITION {number}");
    statement(job, session, &drop, &[], "counts_empty").await
}

/// Takes away what a result says, of the rows `which`.
fn minus(table: &str, sums: &[&str], which: &str) -> String {
    let sums: Vec<String> = sums
        .iter()
        .map(|sum| format!("-t.{sum} AS {sum}"))
        .collect();
    format!(
        "INSERT INTO {table} SELECT * REPLACE ({{number:UInt32}} AS number, {}) FROM {table} AS t \
         WHERE {which} AND t.number IN {{stand:Array(UInt32)}}",
        sums.join(", ")
    )
}

/// The rows of the numbers that the count replaces, as its own.
fn fold(table: &str) -> String {
    format!(
        "INSERT INTO {table} SELECT * REPLACE ({{number:UInt32}} AS number) FROM {table} AS t \
         WHERE t.number IN {{replaces:Array(UInt32)}}"
    )
}

/// The rows of a result that the count changed.
fn left(table: &str, sums: &[&str]) -> String {
    let sums: Vec<String> = sums.iter().map(|sum| format!("{sum} != 0")).collect();
    format!(
        "SELECT '{table}', count() AS wrong FROM {table} FINAL WHERE number = {{number:UInt32}} AND ({}) HAVING wrong > 0",
        sums.join(" OR ")
    )
}
