//! The cut of an answer (docs/spec/api.md#cut): the insert day that its numbers are of, what the tables were computed
//! from, and the parts that every statistics document ends with. The parts of an answer come from tables that end their
//! days one after the other, so the cut is the earliest last day of all of them.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    AvailableDays, Citation, Cited, Complete, Cut, Denominator, Instead, KeptMonth, Missing,
    MissingWord, MonthCoverage, MonthKindCoverage, ProblemField, Question, Rebuilding, Sought,
};
use bigbrotr_core::{Kind, Level};
use bigbrotr_store::Engine;
use bigbrotr_store::migrations;
use clickhouse::{Row, RowOwned, RowRead};
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, first_day, month_name, next_month};
use super::cursor::Cursor;
use crate::denominator::{self, month, month_kindless, month_of};
use crate::doors::{USE_SQL, refused, rows};
use crate::error::date;
use crate::filter::invalid;
use crate::{Budget, Query, ReadError, Rest};

/// The tables that count no relay: the version of the relay map says nothing of them.
const NO_RELAY: [&str; 6] = [
    "active_authors",
    "author_dist",
    "current",
    "deletion",
    "kind_day",
    "seen_day",
];

/// The tables that say which insert days wrote an event of a month: `kind_day` has every month, and `seen_day`, which
/// has one row for all months before 2020 and one for all from 2040 on, the exact insert day after a roll-up too.
const WRITTEN: [&str; 2] = ["kind_day", "seen_day"];

/// Insert days, the first and the last one.
type Days = (u16, u16);

/// The reads of one request.
#[derive(Clone, Copy)]
pub(super) struct Reads<'q> {
    pub(super) q: &'q Query,
    pub(super) rest: Rest,
}

impl<'q> Reads<'q> {
    pub(super) fn new(q: &'q Query, budget: Budget) -> Reads<'q> {
        let rest = Rest::of(budget);
        Reads { q, rest }
    }

    /// The rows of `sql`, the read of `what`, inside the budget of the request.
    pub(super) async fn rows<T: RowOwned + RowRead>(
        &self,
        what: &str,
        sql: &str,
        params: &[(&str, &str)],
    ) -> Result<Vec<T>, ReadError> {
        let read = self.q.read_with(sql, params, what, self.rest);
        self.rest.within(read).await.map_err(|e| {
            let fix = vec!["a shorter since/until".to_owned(), USE_SQL.to_owned()];
            refused(e, Sought::Relay, Some(self.rest.budget), fix)
        })
    }
}

/// The tables of a question.
pub(super) struct Tables {
    /// With no insert day of one of them there is no answer.
    pub(super) needed: &'static [&'static str],
    /// The others that have a row for each insert day: they hold the cut back too, once they have a day.
    pub(super) daily: &'static [&'static str],
    /// Those that the job of a month fills: they are of the day of their run, and never hold the cut back.
    pub(super) monthly: &'static [&'static str],
    /// The one needed table is of the job of a month: each month of the answer has the insert day of its own run.
    pub(super) by_run: bool,
    /// The numbers come from sightings, so a month that is not recorded has none.
    pub(super) sightings: bool,
}

/// A row of `derived_state`.
#[derive(Row, Deserialize)]
struct State {
    tbl: String,
    done_ins: u16,
    canon: u32,
    canon_removed: Option<u32>,
    kept_months: Vec<u32>,
    is_rebuilding: bool,
    updated_ms: i64,
}

/// What the numbers of an answer rest on beside the tables, at the end of its insert day.
#[derive(Default, Row, Deserialize)]
struct Installation {
    /// The import runs that began up to that day.
    imports: Vec<u16>,
    config_hash: String,
}

/// Where an answer starts.
pub(super) enum Start<'a> {
    /// `as_of` of the request.
    Object(Option<u16>),
    Page(Option<u16>, Paging<'a>),
}

pub(super) struct Frame<const N: usize> {
    question: Question,
    filter: Filter,
    /// The last insert day of the answer.
    pub(super) day: u16,
    /// The first and the last month of the filter, YYYYMM.
    pub(super) months: (u32, u32),
    /// `Tables::by_run`: the recorded months that the table holds, each with the insert day of its run.
    pub(super) runs: BTreeMap<u32, u16>,
    /// `Tables::sightings`: the months of the filter that are not recorded.
    pub(super) not_recorded: BTreeSet<u32>,
    /// False when the answer is about one relay that collect does not read now.
    pub(super) is_collected: bool,
    /// The key that the page starts after.
    pub(super) key: Option<[u32; N]>,
    /// The items of a page at most.
    pub(super) limit: usize,
    /// The last insert day that the tables have.
    pub(super) newest: u16,
    states: BTreeMap<String, State>,
    cut: Cut,
}

impl<const N: usize> Frame<N> {
    /// The cut of the answer to `question` with `filter`: the day `as_of`, that of the page before, or the newest one.
    pub(super) async fn open(
        r: Reads<'_>,
        question: Question,
        (filter, range): (Filter, &Range),
        tables: &Tables,
        start: Start<'_>,
    ) -> Result<Frame<N>, ReadError> {
        let (as_of, limit, after) = match start {
            Start::Object(as_of) => (as_of, 1, None),
            Start::Page(as_of, page) => (as_of, rows(page.limit)?, page.after),
        };
        let cursor = after.map(Cursor::read).transpose()?;
        if let Some(day) = as_of
            && !question.per_insert_day()
        {
            return Err(not_kept(question, day, None));
        }
        let off = if tables.sightings {
            unrecorded_days(r).await?
        } else {
            Vec::new()
        };
        let written = written(&off);
        let states = states(r, &[tables.needed, tables.daily, tables.monthly, written]).await?;
        let done = |table: &&str| states.get(*table).map_or(0, |s| s.done_ins);
        let mut needed = tables.needed.iter().chain(written);
        if let Some(table) = needed.find(|t| done(t) == 0) {
            return Err(ReadError::NoStatistics { table });
        }
        // A question that keeps only its last state has the day of its own table, whatever the days of the others.
        let others = tables.daily.iter().chain(written);
        let others = others.filter(|_| question.per_insert_day());
        let days = tables.needed.iter().chain(others).map(done);
        let newest = days.filter(|day| *day > 0).min().unwrap_or_default();

        let mut runs = BTreeMap::new();
        let mut not_recorded = BTreeSet::new();
        if tables.by_run {
            let months = range.months(newest);
            runs = self::runs(r, tables.needed[0], months).await?;
            // a run has the events of its month up to its own day
            let first_off = first_off(r, &off, months, newest).await?;
            let is_off = |(m, day): &(&u32, &u16)| **day <= *runs.get(m).unwrap_or(&newest);
            not_recorded.extend(first_off.iter().filter(is_off).map(|(month, _)| *month));
            runs.retain(|month, _| !not_recorded.contains(month));
        }
        let newest_run = runs.values().max().copied();
        let current = newest_run.unwrap_or(newest);
        if let Some(table) = written
            .iter()
            .find(|t| newest_run.is_some_and(|run| run > done(t)))
        {
            return Err(ReadError::NoStatistics { table });
        }
        let cursor = cursor.map(|c| c.of::<N>(question, &filter.args(), &runs));
        let (key, page) = cursor.transpose()?.unzip();
        let day = match (page, as_of) {
            (Some(page), Some(day)) if page != day => return Err(ReadError::CursorFilterMismatch),
            (Some(page), _) if page > current || !question.per_insert_day() && page != current => {
                return Err(ReadError::CursorFilterMismatch);
            }
            (Some(day), _) | (None, Some(day)) if day != current => {
                let first = first_kept(r).await?.unwrap_or(newest);
                if !(first..=newest).contains(&day) {
                    let available = AvailableDays {
                        from: date(first.into()),
                        to: date(newest.into()),
                        month_ends: Vec::new(),
                    };
                    return Err(not_kept(question, day, Some(available)));
                }
                day
            }
            _ => current,
        };
        let months = range.months(if tables.by_run { newest } else { day });
        if !tables.by_run {
            not_recorded.extend(first_off(r, &off, months, day).await?.into_keys());
        }
        let cut = cut(r, day, &states).await?;
        Ok(Frame {
            question,
            filter,
            day,
            months,
            runs,
            not_recorded,
            is_collected: true,
            key,
            limit,
            newest,
            states,
            cut,
        })
    }

    /// The last insert day of `table`; `None` before its first one.
    fn done(&self, table: &str) -> Option<u16> {
        self.states
            .get(table)
            .map(|s| s.done_ins)
            .filter(|day| *day > 0)
    }

    /// Why a part from `table`, which keeps only its last state, is not in the answer; `None` when it is: at the newest
    /// cut, unless the table is a day ahead of the others.
    pub(super) fn left_out(&self, table: &str) -> Option<MissingWord> {
        match self.done(table) {
            None => Some(MissingWord::NotMeasured),
            Some(day) if day <= self.day && self.day == self.newest => None,
            Some(_) => Some(MissingWord::NotKeptPerInsertDay),
        }
    }

    /// `items`, or `None` with its word in `missing` when the empty list would read as "none exist" and that is not
    /// known. `kinds`: those that were asked for, none for all.
    pub(super) fn known<T>(
        &self,
        q: &Query,
        items: Vec<T>,
        (field, kinds): (&str, &[u16]),
        missing: &mut Missing,
    ) -> Option<Vec<T>> {
        let is_skipped = |k: &u16| q.kinds.level(Kind(*k)) == Level::Skip;
        let is_never_stored = !kinds.is_empty() && kinds.iter().all(is_skipped);
        let word = if !items.is_empty() {
            None
        } else if is_never_stored || !q.collect.runs || !self.is_collected {
            Some(MissingWord::NotCollected)
        } else {
            (!self.not_recorded.is_empty()).then_some(MissingWord::NotRecorded)
        };
        match word {
            Some(word) => {
                missing.0.push((field.to_owned(), word));
                None
            }
            None => Some(items),
        }
    }

    /// The condition that leaves out the months that are not recorded; `month` is an expression of YYYYMM.
    pub(super) fn recorded(&self, month: &str) -> String {
        if self.not_recorded.is_empty() {
            return String::new();
        }
        let months: Vec<String> = self.not_recorded.iter().map(u32::to_string).collect();
        format!(" AND {month} NOT IN ({})", months.join(", "))
    }

    /// `not_recorded` of a document.
    pub(super) fn months_not_recorded(&self) -> Vec<String> {
        self.not_recorded.iter().map(|m| month_name(*m)).collect()
    }

    /// Of the months `runs` of an answer, each with the insert day of its rows in `table`, those that the job keeps as
    /// they were (docs/spec/statistics.md#month-kept).
    pub(super) fn kept(&self, table: &str, runs: &BTreeMap<u32, u16>) -> BTreeSet<(u32, u16)> {
        let kept = self.states.get(table).map_or(&[][..], |s| &s.kept_months);
        let of = runs.iter().filter(|(month, _)| kept.contains(month));
        of.map(|(month, day)| (*month, *day)).collect()
    }

    pub(super) fn complete(&self) -> Complete {
        // a table with no complete day has no good state, and its part of the answer is null
        let rebuilding = self.states.values();
        let rebuilding = rebuilding.filter(|s| s.is_rebuilding && s.done_ins > 0);
        Complete {
            complete_to: date(self.newest.into()),
            rebuilding: rebuilding.min_by_key(|s| s.done_ins).map(|s| Rebuilding {
                since_ms: s.updated_ms,
                good_as_of: date(s.done_ins.into()),
            }),
        }
    }

    pub(super) fn citation(self, denominator: Denominator<'_>) -> Citation {
        let oldest = self.runs.values().min().filter(|day| **day < self.day);
        let oldest = oldest.map(|day| date((*day).into()));
        let cite = self.cut.cite(&Cited {
            question: self.question,
            filter: &self.filter.words(),
            args: &self.filter.args(),
            oldest_run: oldest.as_deref(),
            denominator,
        });
        Citation {
            cut: self.cut,
            cite,
        }
    }

    /// The cursor after the item with the key `key`.
    pub(super) fn next(&self, key: [u32; N]) -> String {
        let of = (self.question, self.filter.args());
        Cursor::after((of.0, &of.1), &self.runs, &key, self.day).text()
    }

    /// Whether the page is a part of the answer: then a read finds the last period of the whole answer, which the
    /// `cite` line names, so every page of a walk has one line.
    pub(super) fn is_part(&self, has_next: bool) -> bool {
        has_next || self.key.is_some()
    }
}

/// `kept` of a document: its months, each with the day of its numbers.
pub(super) fn kept_months(kept: BTreeSet<(u32, u16)>) -> Vec<KeptMonth> {
    kept.into_iter()
        .map(|(month, day)| KeptMonth::new(month_name(month), date(day.into())))
        .collect()
}

fn not_kept(question: Question, day: u16, available: Option<AvailableDays>) -> ReadError {
    ReadError::CutNotKept {
        as_of: date(day.into()),
        available,
        instead: match question {
            Question::Authors => Instead::Recipe(12),
            Question::Overlap => Instead::Recipe(13),
            Question::Replication(_) => Instead::Methods("statistics.md#replication-month"),
            _ => Instead::Methods("statistics.md#reads"),
        },
    }
}

/// The rows of `derived_state` of the tables `names`.
async fn states(r: Reads<'_>, names: &[&[&str]]) -> Result<BTreeMap<String, State>, ReadError> {
    let names = names.concat();
    let sql = format!(
        "SELECT toString(tbl) AS tbl, done_ins, canon, canon_removed, kept_months, \
         toBool(state = 'rebuilding') AS is_rebuilding, \
         toUnixTimestamp64Milli(updated) AS updated_ms FROM bigbrotr.derived_state FINAL WHERE derived_state.tbl IN ('{}')",
        names.join("', '")
    );
    let states: Vec<State> = r.rows("state of the statistics", &sql, &[]).await?;
    Ok(states.into_iter().map(|s| (s.tbl.clone(), s)).collect())
}

/// The last insert day of the daily table `table`, and whether each month of the last `days` days up to it is
/// recorded.
pub(super) async fn newest(
    r: Reads<'_>,
    table: &'static str,
    days: u16,
) -> Result<(u16, bool), ReadError> {
    let off = unrecorded_days(r).await?;
    let tables = [&[table][..], written(&off)].concat();
    let states = states(r, &[&tables]).await?;
    let mut day = u16::MAX;
    for table in tables {
        match states.get(table).map_or(0, |s| s.done_ins) {
            0 => return Err(ReadError::NoStatistics { table }),
            done => day = day.min(done),
        }
    }
    let months = (month_of(day.saturating_sub(days - 1)), month_of(day));
    let is_recorded = first_off(r, &off, months, day).await?.is_empty();
    Ok((day, is_recorded))
}

/// The recorded months from `from` to `to` that `table`, one of the job of a month, holds, each with the insert day of
/// its run. A run replaces its month whole, so one row of a part has the day of all.
pub(super) async fn runs(
    r: Reads<'_>,
    table: &str,
    (from, to): (u32, u32),
) -> Result<BTreeMap<u32, u16>, ReadError> {
    let sql = format!(
        "SELECT month, max(as_of) FROM bigbrotr.{table} \
         WHERE month BETWEEN {from} AND {to} AND _part_offset = 0 GROUP BY month"
    );
    let runs: Vec<(u32, u16)> = r.rows("runs of a monthly table", &sql, &[]).await?;
    Ok(runs.into_iter().collect())
}

/// The insert days on which collect ran without provenance at some instant (docs/spec/api.md#res-event).
async fn unrecorded_days(r: Reads<'_>) -> Result<Vec<Days>, ReadError> {
    let sql = "SELECT toUnixTimestamp64Milli(at) AS ms, toBool(provenance = 'off') AS is_off \
               FROM bigbrotr.config_log ORDER BY ms";
    let starts: Vec<(i64, bool)> = r.rows("periods of provenance", sql, &[]).await?;
    Ok(days_off(&starts))
}

/// The days that hold some instant of a period with provenance `off`; `starts`: when each period begins, and whether
/// it is one. The last period has no end.
fn days_off(starts: &[(i64, bool)]) -> Vec<Days> {
    let day = |ms: i64| u16::try_from(ms.max(0) / 86_400_000).unwrap_or(u16::MAX);
    let ends = starts.iter().skip(1).map(|(next, _)| day(next - 1));
    let mut days: Vec<Days> = Vec::new();
    for ((start, is_off), end) in starts.iter().zip(ends.chain([u16::MAX])) {
        if !is_off {
            continue;
        }
        // a period of no length still has its instant
        let (first, last) = (day(*start), end.max(day(*start)));
        match days.last_mut() {
            Some((_, before)) if first <= before.saturating_add(1) => *before = last.max(*before),
            _ => days.push((first, last)),
        }
    }
    days
}

/// The tables that a question over sightings needs too when collect ran without provenance on the days `off`.
fn written(off: &[Days]) -> &'static [&'static str] {
    if off.is_empty() { &[] } else { &WRITTEN }
}

/// Of the months from `from` to `to` each with an event that was first written up to the insert day `day` on one of
/// the days `off`, with the first such day: without provenance the event has no sighting, so the month is not recorded
/// (docs/spec/statistics.md#rules, rule 7).
async fn first_off(
    r: Reads<'_>,
    off: &[Days],
    (from, to): (u32, u32),
    day: u16,
) -> Result<BTreeMap<u32, u16>, ReadError> {
    if off.is_empty() {
        return Ok(BTreeMap::new());
    }
    let off = off
        .iter()
        .map(|(first, last)| format!("ins BETWEEN {first} AND {last}"));
    let sql = format!(
        "SELECT k.month, toUInt16(o.first) FROM (\
           SELECT DISTINCT toYYYYMM(day) AS month, \
                  multiIf(month < 202001, toDate(0), month >= 204001, toDate('2040-01-01'), toStartOfMonth(day)) AS seen \
           FROM bigbrotr.kind_day WHERE n > 0 AND ins <= {day} AND toYYYYMM(day) BETWEEN {from} AND {to}) AS k \
         INNER JOIN (SELECT month, min(ins) AS first FROM bigbrotr.seen_day \
                     WHERE events > 0 AND ins <= {day} AND ({off}) GROUP BY month) AS o ON o.month = k.seen",
        off = off.collect::<Vec<_>>().join(" OR ")
    );
    let months: Vec<(u32, u16)> = r.rows("months not recorded", &sql, &[]).await?;
    Ok(months.into_iter().collect())
}

/// The first insert day that can be asked for: the first one of the installation, or the first day after the newest
/// month that `keep` removed. `None` while the installation has no event.
async fn first_kept(r: Reads<'_>) -> Result<Option<u16>, ReadError> {
    let sql = "SELECT toUInt16(min(ins)), toUInt32(ifNull((SELECT max(arrayMax(JSONExtract(arg, 'Array(UInt32)'))) \
               FROM bigbrotr.prune_log FINAL WHERE what = 'keep'), 0)) FROM bigbrotr.kind_day";
    let found: Vec<(u16, u32)> = r.rows("first insert day", sql, &[]).await?;
    let (first, removed) = found.first().copied().unwrap_or_default();
    let kept = if removed == 0 {
        first
    } else {
        first.max(first_day(next_month(removed)))
    };
    Ok((first > 0).then_some(kept))
}

/// The cut at the end of the insert day `day`.
async fn cut(r: Reads<'_>, day: u16, states: &BTreeMap<String, State>) -> Result<Cut, ReadError> {
    let end = format!("toDateTime64({}, 3, 'UTC')", (u32::from(day) + 1) * 86_400);
    let sql = format!(
        "SELECT (SELECT arraySort(groupArray(id)) FROM bigbrotr.imports FINAL WHERE started < {end}) AS imports, \
         substring(argMax(lower(hex(c.config_hash)), at), 1, 12) AS config_hash \
         FROM bigbrotr.config_log AS c WHERE at < {end}"
    );
    let found: Vec<Installation> = r.rows("cut of the answer", &sql, &[]).await?;
    let Installation {
        imports,
        config_hash,
    } = found.into_iter().next().unwrap_or_default();
    let done = || states.values().filter(|s| s.done_ins > 0);
    let of_relays = done().filter(|s| !NO_RELAY.contains(&s.tbl.as_str()));
    let canon = of_relays.map(|s| s.canon).min();
    let schema = migrations::list(Engine::ClickHouse).last();
    Ok(Cut {
        as_of: date(day.into()),
        source: r.q.source.clone(),
        canon: canon.or(done().map(|s| s.canon).min()).unwrap_or_default(),
        canon_removed: done().filter_map(|s| s.canon_removed).min(),
        imports,
        config_hash: if config_hash.is_empty() {
            "none".to_owned()
        } else {
            config_hash
        },
        schema: schema.map_or(0, |m| m.version),
        software: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

/// The coverage of the months `page` of a page, and what the `cite` line says of the month `last` of the answer.
pub(super) async fn of_months(
    r: Reads<'_>,
    page: BTreeSet<u32>,
    last: Option<u32>,
    day: u16,
) -> Result<(Vec<MonthCoverage>, Denominator<'static>), ReadError> {
    let asked = asked(&page, last);
    if asked.is_empty() {
        return Ok((Vec::new(), Denominator::None));
    }
    let found = month_kindless(r.q, &asked, day, r.rest).await?;
    let covered = |c: &MonthCoverage| (c.relays_covered, c.relays_collected);
    Ok(split(asked, found.of, &page, last, covered))
}

/// `of_months` for months with a kind.
pub(super) async fn of_months_and_kinds(
    r: Reads<'_>,
    page: BTreeSet<(u32, u16)>,
    last: Option<(u32, u16)>,
    day: u16,
) -> Result<(Vec<MonthKindCoverage>, Denominator<'static>), ReadError> {
    let asked = asked(&page, last);
    if asked.is_empty() {
        return Ok((Vec::new(), Denominator::None));
    }
    let found = month(r.q, &asked, day, r.rest).await?;
    let covered = |c: &MonthKindCoverage| (c.relays_covered, c.relays_collected);
    Ok(split(asked, found.of, &page, last, covered))
}

fn asked<K: Copy + Ord>(page: &BTreeSet<K>, last: Option<K>) -> Vec<K> {
    let mut asked = page.clone();
    asked.extend(last);
    asked.into_iter().collect()
}

fn split<K: Copy + Ord, T>(
    asked: Vec<K>,
    found: Vec<denominator::Denominator<T>>,
    page: &BTreeSet<K>,
    last: Option<K>,
    covered: impl Fn(&T) -> (u64, u64),
) -> (Vec<T>, Denominator<'static>) {
    let mut slot = Denominator::None;
    let mut coverage = Vec::new();
    for (key, found) in asked.into_iter().zip(found) {
        if let denominator::Denominator::Of(found) = found {
            if last == Some(key) {
                let (covered, collected) = covered(&found);
                slot = Denominator::Covered { covered, collected };
            }
            if page.contains(&key) {
                coverage.push(found);
            }
        }
    }
    (coverage, slot)
}

/// The registry number and the URL of the canonical relay of `url`, any address of it; `404` for one that the registry
/// does not hold.
pub(super) async fn canonical(
    r: Reads<'_>,
    url: &bigbrotr_core::url::RelayUrl,
) -> Result<(u32, String), ReadError> {
    let sql = "SELECT id, argMax(url, discovered_at) FROM bigbrotr.relays WHERE id IN (\
               SELECT dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(id), id) FROM bigbrotr.relays \
               WHERE url = {relay:String}) GROUP BY id";
    let found: Vec<(u32, String)> = r
        .rows("canonical relay", sql, &[("relay", url.as_str())])
        .await?;
    let found = found.into_iter().next();
    found.ok_or_else(|| ReadError::NoRelay { url: url.clone() })
}

/// The refusal of one parameter of a question.
pub(super) fn bad(field: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(field, reason.to_owned())])
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a day is without provenance when a period with `off` holds some instant of it, the day of each switch
    // included; a restart with the same value cuts no period, the last period goes on, and a period that starts at
    // midnight has nothing of the day before. Source of truth: docs/spec/api.md#res-event, "Provenance `off`".
    #[test]
    fn days_without_provenance() {
        const DAY: i64 = 86_400_000;
        let at = |day: i64, ms: i64| day * DAY + ms;
        let days = |starts: &[(i64, bool)]| days_off(starts);
        assert_eq!(days(&[]), []);
        assert_eq!(days(&[(at(10, 5), false), (at(12, 0), false)]), []);
        assert_eq!(days(&[(at(10, 5), true)]), [(10, u16::MAX)]);
        assert_eq!(
            days(&[(at(10, 5), true), (at(12, 0), false), (at(20, 1), false)]),
            [(10, 11)]
        );
        assert_eq!(days(&[(at(10, 5), true), (at(12, 1), false)]), [(10, 12)]);
        assert_eq!(
            days(&[
                (at(10, 5), true),
                (at(12, 1), true),
                (at(14, 1), false),
                (at(20, 1), true),
                (at(20, 9), false)
            ]),
            [(10, 14), (20, 20)]
        );
        assert_eq!(days(&[(at(10, 0), true), (at(10, 0), false)]), [(10, 10)]);
        assert_eq!(days(&[(-5, true), (at(70_000, 0), false)]), [(0, u16::MAX)]);
    }
}
