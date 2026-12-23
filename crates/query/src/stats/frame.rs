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

use super::ask::{Filter, Paging, first_day, month_name, next_month};
use super::cursor::Cursor;
use crate::denominator::{self, month, month_kindless};
use crate::doors::{USE_SQL, refused, rows};
use crate::error::date;
use crate::filter::invalid;
use crate::{Budget, Query, ReadError, Rest};

/// The tables that count no relay: the version of the relay map says nothing of them.
const NO_RELAY: [&str; 5] = [
    "active_authors",
    "author_dist",
    "current",
    "deletion",
    "kind_day",
];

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
    /// Collect ran with provenance `off` in some period up to that day.
    is_unrecorded: bool,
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
    /// The key that the page starts after.
    pub(super) key: Option<[u32; N]>,
    /// The items of a page at most.
    pub(super) limit: usize,
    /// The newest day that can be asked for.
    newest: u16,
    states: BTreeMap<String, State>,
    cut: Cut,
    /// Collect ran with provenance `off` in some period up to `day`.
    is_unrecorded: bool,
}

impl<const N: usize> Frame<N> {
    /// The cut of the answer to `question` with `filter`: the day `as_of`, that of the page before, or the newest one.
    pub(super) async fn open(
        r: Reads<'_>,
        question: Question,
        filter: Filter,
        tables: &Tables,
        start: Start<'_>,
    ) -> Result<Frame<N>, ReadError> {
        let (as_of, limit, after) = match start {
            Start::Object(as_of) => (as_of, 1, None),
            Start::Page(as_of, page) => (as_of, rows(page.limit)?, page.after),
        };
        let cursor = after.map(|text| Cursor::read::<N>(text, question, &filter.args()));
        let (key, page) = cursor.transpose()?.unzip();
        if let Some(day) = as_of
            && !question.per_insert_day()
        {
            return Err(not_kept(question, day, None));
        }
        let states = states(r, tables).await?;
        let done = |table: &&str| states.get(*table).map_or(0, |s| s.done_ins);
        if let Some(table) = tables.needed.iter().find(|t| done(t) == 0) {
            return Err(ReadError::NoStatistics { table });
        }
        // A question that keeps only its last state has the day of its own table, whatever the days of the others.
        let daily = tables.daily.iter().filter(|_| question.per_insert_day());
        let days = tables.needed.iter().chain(daily).map(done);
        let newest = days.filter(|day| *day > 0).min().unwrap_or_default();
        let day = match (page, as_of) {
            (Some(page), Some(day)) if page != day => return Err(ReadError::CursorFilterMismatch),
            (Some(page), _) if page > newest || !question.per_insert_day() && page != newest => {
                return Err(ReadError::CursorFilterMismatch);
            }
            (Some(day), _) | (None, Some(day)) if day != newest => {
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
            _ => newest,
        };
        let (cut, is_unrecorded) = cut(r, day, &states).await?;
        Ok(Frame {
            question,
            filter,
            day,
            key,
            limit,
            newest,
            states,
            cut,
            is_unrecorded,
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
    /// known. `kinds`: those that were asked for, none for all; `sightings`: whether the numbers come from them.
    pub(super) fn known<T>(
        &self,
        q: &Query,
        items: Vec<T>,
        (field, kinds, sightings): (&str, &[u16], bool),
        missing: &mut Missing,
    ) -> Option<Vec<T>> {
        let is_skipped = |k: &u16| q.kinds.level(Kind(*k)) == Level::Skip;
        let is_never_stored = !kinds.is_empty() && kinds.iter().all(is_skipped);
        let word = if !items.is_empty() {
            None
        } else if is_never_stored || !q.collect.runs {
            Some(MissingWord::NotCollected)
        } else {
            (sightings && self.is_unrecorded).then_some(MissingWord::NotRecorded)
        };
        match word {
            Some(word) => {
                missing.0.push((field.to_owned(), word));
                None
            }
            None => Some(items),
        }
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
        let cite = self.cut.cite(&Cited {
            question: self.question,
            filter: &self.filter.words(),
            args: &self.filter.args(),
            denominator,
        });
        Citation {
            cut: self.cut,
            cite,
        }
    }

    /// The cursor after the item with the key `key`.
    pub(super) fn next(&self, key: [u32; N]) -> String {
        Cursor::after(self.question, &self.filter.args(), &key, self.day).text()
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

async fn states(r: Reads<'_>, tables: &Tables) -> Result<BTreeMap<String, State>, ReadError> {
    let names = [tables.needed, tables.daily, tables.monthly].concat();
    let sql = format!(
        "SELECT toString(tbl) AS tbl, done_ins, canon, canon_removed, kept_months, \
         toBool(state = 'rebuilding') AS is_rebuilding, \
         toUnixTimestamp64Milli(updated) AS updated_ms FROM bigbrotr.derived_state FINAL WHERE derived_state.tbl IN ('{}')",
        names.join("', '")
    );
    let states: Vec<State> = r.rows("state of the statistics", &sql, &[]).await?;
    Ok(states.into_iter().map(|s| (s.tbl.clone(), s)).collect())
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

/// The cut at the end of the insert day `day`, and whether a period up to it had provenance `off`.
async fn cut(
    r: Reads<'_>,
    day: u16,
    states: &BTreeMap<String, State>,
) -> Result<(Cut, bool), ReadError> {
    let end = format!("toDateTime64({}, 3, 'UTC')", (u32::from(day) + 1) * 86_400);
    let sql = format!(
        "SELECT (SELECT arraySort(groupArray(id)) FROM bigbrotr.imports FINAL WHERE started < {end}) AS imports, \
         substring(argMax(lower(hex(c.config_hash)), at), 1, 12) AS config_hash, \
         toBool(countIf(provenance = 'off') > 0) AS is_unrecorded \
         FROM bigbrotr.config_log AS c WHERE at < {end}"
    );
    let found: Vec<Installation> = r.rows("cut of the answer", &sql, &[]).await?;
    let Installation {
        imports,
        config_hash,
        is_unrecorded,
    } = found.into_iter().next().unwrap_or_default();
    let done = || states.values().filter(|s| s.done_ins > 0);
    let of_relays = done().filter(|s| !NO_RELAY.contains(&s.tbl.as_str()));
    let canon = of_relays.map(|s| s.canon).min();
    let schema = migrations::list(Engine::ClickHouse).last();
    let cut = Cut {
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
    };
    Ok((cut, is_unrecorded))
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
