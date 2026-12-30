//! The cut of an answer (docs/spec/api.md#cut): the insert day that its numbers are of, what the tables were computed
//! from, and the parts that every statistics document ends with. The parts of an answer come from tables that end their
//! days one after the other, so the cut is the earliest last day of all of them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use bigbrotr_core::doc::{
    AnswerRange, AvailableDays, Citation, Cited, Complete, Cost, Cut, Denominator, FailedTable,
    KeptMonth, Link, Missing, MissingWord, MonthCoverage, MonthKindCoverage, ProblemField,
    Question, Rebuilding, Sought, StatsLinks, StatsPage, params_slot,
};
use bigbrotr_core::unix_ms;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_store::Engine;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::migrations;
use bigbrotr_store::periods::{PeriodRow, Periods};
use clickhouse::{Row, RowOwned, RowRead};
use serde::{Deserialize, Serialize};

use super::ask::{Filter, Paging, Range, first_day, next_month};
use super::compare::Months;
use super::cursor::Cursor;
use super::first_month::NoMonth;
use crate::complete::Ground;
use crate::denominator::{self, Weights, month_kindless_weighed, month_name, month_weighed};
use crate::doors::{USE_SQL, of_relay, refused, rows};
use crate::error::date;
use crate::failed;
use crate::filter::invalid;
use crate::provenance::{Days, is_in};
use crate::{Budget, Query, ReadError, Rest};

/// The tables that count no relay: the version of the relay map says nothing of them.
const NO_RELAY: [&str; 9] = [
    "active_authors",
    "author_dist",
    "author_volume_month",
    "cited_day",
    "deletion_log",
    "kind_day",
    "seen_day",
    "zap_month",
    "zap_signer_month",
];

/// The tables that say which insert days wrote an event of a month: `kind_day` has every month, and `seen_day`, which
/// has one row for all months before 2020 and one for all from 2040 on, the exact insert day after a roll-up too.
const WRITTEN: [&str; 2] = ["kind_day", "seen_day"];

/// The reads of one request.
#[derive(Clone, Copy)]
pub(super) struct Reads<'q> {
    pub(super) q: &'q Query,
    pub(super) rest: Rest,
    /// What a client changes when a read does not fit the budget.
    pub(super) fix: &'static [&'static str],
}

impl<'q> Reads<'q> {
    pub(super) fn new(q: &'q Query, budget: Budget) -> Reads<'q> {
        Reads {
            q,
            rest: Rest::of(budget),
            fix: &["a shorter since/until", USE_SQL],
        }
    }

    /// The same reads over every stored event, also of the kinds that a reader without a token does not get: only for a
    /// number over all events, which names nobody.
    pub(super) fn whole(self) -> Reads<'q> {
        Reads {
            q: self.q.whole(),
            ..self
        }
    }

    /// The same reads, of an answer in which a client changes `fix` when it does not fit the budget.
    pub(super) fn with_fix(self, fix: &'static [&'static str]) -> Reads<'q> {
        Reads { fix, ..self }
    }

    /// The reads of a part of a document that takes no period.
    pub(super) fn of_part(q: &'q Query, rest: Rest) -> Reads<'q> {
        let fix = &[USE_SQL];
        Reads { q, rest, fix }
    }

    /// The rows of `sql`, the read of `what`, inside the budget of the request.
    pub(super) async fn rows<T: RowOwned + RowRead>(
        &self,
        what: &str,
        sql: &str,
        params: &[(&str, &str)],
    ) -> Result<Vec<T>, ReadError> {
        self.within(self.q.read_with(sql, params, what, self.rest))
            .await
    }

    /// What tells whether a number over the tags of a kind is known.
    pub(super) async fn periods(&self) -> Result<Periods, ReadError> {
        let rows = self
            .rows("levels of the periods", Periods::SQL, &[])
            .await?;
        Ok(self.q.periods_of(rows).await?)
    }

    /// The refusal of a question whose `tables` have no insert day.
    pub(super) async fn no_statistics(&self, tables: &[&str]) -> ReadError {
        match self.within(self.q.first_count(tables, self.rest)).await {
            Ok(first) => ReadError::NoStatistics(first),
            Err(e) => e,
        }
    }

    /// The database of the tables.
    pub(super) fn database(&self) -> &str {
        &self.q.target.database
    }

    /// What `read` gives, inside the budget of the request.
    pub(super) async fn within<T>(
        &self,
        read: impl Future<Output = Result<T, LookupError>>,
    ) -> Result<T, ReadError> {
        self.rest.within(read).await.map_err(|e| {
            let fix = self.fix.iter().map(|fix| (*fix).to_owned()).collect();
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
    pub(super) by_run: Option<ByRun>,
    pub(super) origin: Origin,
}

/// A table that the job of a month fills.
#[derive(Clone, Copy)]
pub(super) struct ByRun {
    /// The SQL of the month of a row, YYYYMM.
    pub(super) month: &'static str,
    /// The table of the day job that has rows of each month to count, its months first in its key.
    pub(super) fed_by: &'static str,
    /// The SQL of the month of a row of it, YYYYMM; 0 for a row that no month counts.
    pub(super) fed_month: &'static str,
}

/// The pairs of an event and a relay.
pub(super) const OF_PAIRS: ByRun = ByRun {
    month: "month",
    fed_by: "replication",
    fed_month: "month",
};

/// What the rows of the tables of a question are counted from: it says when there is no number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    /// The events, and what collect asked the relays.
    Record,
    /// The sightings of the events: a month that is not recorded has none.
    Sightings,
    /// The rounds of the census: its days are the ended UTC days, whatever collect does.
    Census,
}

impl Origin {
    /// The role that these rows come from does not run.
    pub(super) async fn is_off(self, r: Reads<'_>) -> Result<bool, ReadError> {
        match self {
            Origin::Census => Ok(!r.within(async { Ok(r.q.runs_census().await?) }).await?),
            Origin::Record | Origin::Sightings => Ok(!r.q.collect.runs),
        }
    }
}

impl Tables {
    /// The last insert day of an answer to `question`, each table at its day `done` (0: none yet). `written` are those
    /// that a question over sightings needs too. 0 before the first day.
    pub(super) fn newest(
        &self,
        question: Question,
        written: &[&str],
        done: impl Fn(&str) -> u16,
    ) -> u16 {
        // A question that keeps only its last state has the day of its own table, whatever the days of the others.
        let others = self.daily.iter().chain(written);
        let others = others.filter(|_| question.per_insert_day());
        let days = self.needed.iter().chain(others).map(|table| done(table));
        days.filter(|day| *day > 0).min().unwrap_or_default()
    }
}

/// A row of `derived_state`.
#[derive(Row, Deserialize)]
pub(super) struct State {
    tbl: String,
    pub(super) done_ins: u16,
    canon: u32,
    canon_removed: Option<u32>,
    pub(super) kept_months: Vec<u32>,
    moved_months: Vec<u32>,
    pub(super) is_rebuilding: bool,
    updated_ms: i64,
}

impl State {
    /// The state of `table` at the end of yesterday when no role gives it a row.
    fn of_nothing(table: &str) -> State {
        let today = unix_ms(SystemTime::now()) / 86_400_000;
        State {
            tbl: table.to_owned(),
            done_ins: u16::try_from(today - 1).unwrap_or_default(),
            canon: 0,
            canon_removed: None,
            kept_months: Vec::new(),
            moved_months: Vec::new(),
            is_rebuilding: false,
            updated_ms: 0,
        }
    }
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
    /// That of the filter, with its start written out.
    range: Range,
    /// The request for the same answer: it names the insert day where an answer at an earlier one is exact.
    link: Link,
    /// The last insert day of the answer.
    pub(super) day: u16,
    /// The first and the last day of the range.
    pub(super) days: (u16, u16),
    /// The first and the last month of the range, YYYYMM.
    pub(super) months: (u32, u32),
    /// `Tables::by_run`: the recorded months of the answer that the table holds, each with the insert day of its run.
    pub(super) runs: BTreeMap<u32, u16>,
    /// `Origin::Sightings`: the months of the filter, and those that they stand against, that are not recorded.
    pub(super) not_recorded: BTreeSet<u32>,
    /// False when the answer is about one relay that collect does not read now.
    pub(super) is_collected: bool,
    origin: Origin,
    /// The role that gives the numbers does not run. Those that the census left are then of days gone by.
    pub(super) is_off: bool,
    /// The key that the page starts after.
    pub(super) key: Option<[u64; N]>,
    /// The items of a page at most.
    pub(super) limit: usize,
    /// The last insert day that the tables have.
    pub(super) newest: u16,
    states: BTreeMap<String, State>,
    /// The tables that failed, of any question; `None`: not known (`Query::failed`).
    failed: Option<Vec<FailedTable>>,
    /// `Tables::by_run`: why no month of the answer is counted.
    no_month: Option<NoMonth>,
    /// The role that gives the numbers is off and never gave one: there is no number at all.
    holds_nothing: bool,
    cut: Cut,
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
        let (as_of, limit, after) = match &start {
            Start::Object(as_of) => (*as_of, 1, None),
            Start::Page(as_of, page) => (*as_of, rows(page.limit)?, page.after),
        };
        let cursor = after.map(Cursor::read).transpose()?;
        if let Some(day) = as_of
            && !question.per_insert_day()
        {
            return Err(not_kept(question, day, None));
        }
        let off = if tables.origin == Origin::Sightings {
            r.within(r.q.unrecorded_days(r.rest)).await?
        } else {
            Vec::new()
        };
        let written = written(&off);
        let of = [tables.needed, tables.daily, tables.monthly, written];
        let is_off = tables.origin.is_off(r).await?;
        let (states, holds_nothing) = states(r, &of, is_off).await?;
        let done = |table: &str| states.get(table).map_or(0, |s| s.done_ins);
        let needed = tables.needed.iter().chain(written).copied();
        let lacking: Vec<&str> = needed.filter(|t| done(t) == 0).collect();
        if !lacking.is_empty() {
            let of_months = tables.by_run.filter(|_| done(tables.needed[0]) == 0);
            return Err(match of_months {
                Some(by) => {
                    let table = tables.needed[0];
                    let is_rebuilding = states.get(table).is_some_and(|s| s.is_rebuilding);
                    r.no_month((table, by), is_rebuilding).await
                }
                None => r.no_statistics(&lacking).await,
            });
        }
        let failed = r.q.failed(r.rest).await;
        let newest = tables.newest(question, written, done);
        let range = |cut| filter.range.with_its_start(filter.period, cut);

        let mut runs = BTreeMap::new();
        let mut not_recorded = BTreeSet::new();
        let mut no_month = None;
        if let Some(by) = tables.by_run {
            let table = tables.needed[0];
            let asked = range(newest).months(newest);
            let months = Months::of(asked, filter.compare);
            runs = self::runs(r, (table, by.month), months.span()).await?;
            let is_asked = |month: &u32| (asked.0..=asked.1).contains(month);
            if let Some(state) = states.get(table).filter(|_| !runs.keys().any(is_asked)) {
                no_month = r.uncounted((table, by), asked, state).await?;
            }
            // a run has the events of its month up to its own day
            let first_off = first_off(r, &off, months.span(), newest).await?;
            let is_off = |(m, day): &(&u32, &u16)| {
                months.has(**m) && **day <= *runs.get(m).unwrap_or(&newest)
            };
            not_recorded.extend(first_off.iter().filter(is_off).map(|(month, _)| *month));
            runs.retain(|month, _| months.has(*month) && !not_recorded.contains(month));
        }
        let newest_run = runs.values().max().copied();
        let current = newest_run.unwrap_or(newest);
        if written
            .iter()
            .any(|t| newest_run.is_some_and(|run| run > done(t)))
        {
            return Err(r.no_statistics(written).await);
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
        let to = if tables.by_run.is_some() { newest } else { day };
        let range = range(to);
        let (days, months) = (range.days(to), range.months(to));
        let of_answer = Months::of(months, filter.compare);
        if tables.by_run.is_none() {
            let first_off = first_off(r, &off, of_answer.span(), day).await?;
            not_recorded.extend(first_off.into_keys().filter(|month| of_answer.has(*month)));
        }
        let cut = cut(r, day, &states, |month| of_answer.has(month)).await?;
        let mut link = filter.link(question);
        if question.per_insert_day() {
            link = link.with("as_of", &date(day.into()));
        }
        if let Start::Page(_, page) = &start {
            link = link.page(page.limit.into(), page.after);
        }
        Ok(Frame {
            question,
            filter,
            range,
            link,
            day,
            days,
            months,
            runs,
            not_recorded,
            is_collected: true,
            origin: tables.origin,
            is_off,
            key,
            limit,
            newest,
            states,
            failed,
            no_month,
            holds_nothing,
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

    /// Why a part from `table`, one of `Tables::daily`, is not in the answer: the table has no insert day yet.
    pub(super) fn not_yet(&self, table: &str) -> Option<MissingWord> {
        match self.done(table) {
            _ if self.holds_nothing => Some(MissingWord::NotCollected),
            None => {
                let failed = self.failed.as_deref().unwrap_or_default();
                let failed = failed::of(failed, |name| name == table, None);
                Some(failed.map_or(MissingWord::NotYet, |_| MissingWord::Failed))
            }
            Some(_) => None,
        }
    }

    /// Why a part from `table`, which keeps only its last state, is not in the answer; `None` when it is: at the newest
    /// cut, unless the table is a day ahead of the others.
    pub(super) fn left_out(&self, table: &str) -> Option<MissingWord> {
        self.not_yet(table).or_else(|| {
            let is_newest = self.day == self.newest;
            let ahead = self.done(table).is_some_and(|day| day > self.day);
            (ahead || !is_newest).then_some(MissingWord::NotKeptPerInsertDay)
        })
    }

    /// `items`, or `None` with its word in `missing` when the empty list would read as "none exist" and that is not
    /// known. `kinds`: those that were asked for, none for all. With no counted month of those that a question of whole
    /// months asked for, it is the refusal that says when the first one is.
    pub(super) fn known<T>(
        &self,
        q: &Query,
        items: Vec<T>,
        (field, kinds): (&str, &[u16]),
        missing: &mut Missing,
    ) -> Result<Option<Vec<T>>, ReadError> {
        let word = if self.origin == Origin::Census {
            // what collect does says nothing of the rounds
            self.is_off.then_some(MissingWord::NotMeasured)
        } else if !items.is_empty() {
            None
        } else if q.skips(kinds) || !self.is_collected || !q.collect.runs && self.no_month.is_none()
        {
            // where collect does not run, an import can have brought events of the months
            Some(MissingWord::NotCollected)
        } else {
            let mut months = self.not_recorded.iter();
            let is_asked = |month: &u32| (self.months.0..=self.months.1).contains(month);
            match &self.no_month {
                _ if months.any(is_asked) => Some(MissingWord::NotRecorded),
                Some(NoMonth::Until(first)) => return Err(ReadError::NoStatistics(first.clone())),
                why => why.as_ref().map(NoMonth::word),
            }
        };
        Ok(match word {
            Some(word) => {
                missing.0.push((field.to_owned(), word));
                None
            }
            None => Some(items),
        })
    }

    /// `known` for the part `field` of a document of one relay, from `table` of the job of the months, with a word for a wait
    /// too. `is_counted`: the table has a row of one of the months.
    pub(super) async fn known_of_months<T>(
        &self,
        r: Reads<'_>,
        (table, is_counted): (&str, bool),
        items: Vec<T>,
        field: &str,
        missing: &mut Missing,
    ) -> Result<Option<Vec<T>>, ReadError> {
        let items = self.known(r.q, items, (field, &[]), missing)?;
        if is_counted || !items.as_ref().is_some_and(Vec::is_empty) {
            return Ok(items);
        }
        let Some(state) = self.states.get(table) else {
            return Ok(items);
        };
        let why = r.uncounted((table, OF_PAIRS), self.months, state).await?;
        Ok(match why {
            Some(why) => {
                missing.0.push((field.to_owned(), why.word()));
                None
            }
            None => items,
        })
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

    /// The failed table that the answer lacks rows of: one whose days are of an earlier cut are not missing in it.
    fn failed_table(&self) -> Option<&FailedTable> {
        let is_newest = self.day == self.newest || !self.question.per_insert_day();
        let is_read = |table: &str| is_newest && self.states.contains_key(table);
        failed::of(self.failed.as_deref()?, is_read, Some(self.months))
    }

    /// The last insert day that the tables of the answer have.
    pub(super) fn complete_to(&self) -> String {
        date(self.newest.into())
    }

    /// How complete the tables of the answer are; `missing` gets the word of what is not known of it.
    pub(super) fn complete(&self, missing: &mut Missing) -> Complete {
        missing.0.extend(failed::not_read(self.failed.as_ref()));
        // a table with no complete day has no good state, and its part of the answer is null
        let rebuilding = self.states.values();
        let rebuilding = rebuilding.filter(|s| s.is_rebuilding && s.done_ins > 0);
        Complete {
            complete_to: self.complete_to(),
            rebuilding: rebuilding.min_by_key(|s| s.done_ins).map(|s| Rebuilding {
                since_ms: s.updated_ms,
                good_as_of: date(s.done_ins.into()),
            }),
            failed: self.failed_table().cloned(),
        }
    }

    /// The periods of the answer, and the command that gives all of them when the request named no start.
    pub(super) fn range(&self) -> AnswerRange {
        self.filter
            .answer_range(self.question, self.range, self.day)
    }

    /// The citation of an answer whose numbers stand beside their denominators: it names the `params` of the answer.
    pub(super) fn citation_with(self, params: &impl Serialize) -> Result<Citation, ReadError> {
        let slot = params_slot(params).map_err(|e| ReadError::Row {
            view: "params",
            detail: e.to_string(),
        })?;
        Ok(self.citation(Denominator::Params(&slot)))
    }

    pub(super) fn citation(self, denominator: Denominator<'_>) -> Citation {
        // the answer of one relay has days and months, and no one start says both: its insert day gives it again
        let range = match self.question {
            Question::Relay => self.filter.range,
            _ => self.range,
        };
        let oldest = self.runs.values().min().filter(|day| **day < self.day);
        let oldest = oldest.map(|day| date((*day).into()));
        cite(
            self.cut,
            self.question,
            &self.filter.with(range),
            oldest.as_deref(),
            denominator,
        )
    }

    /// What the document ends with; `next` is the cursor of the next page.
    pub(super) fn page(&self, next: Option<String>) -> StatsPage {
        StatsPage {
            next,
            plan: format!("stats.{}", self.question.word().replace('-', "_")),
            cost: Cost::default(),
            links: self.links(),
        }
    }

    pub(super) fn links(&self) -> StatsLinks {
        links(self.question, self.link.clone())
    }

    /// Adds to the words of the filter what only the day of the answer says.
    pub(super) fn word(&mut self, word: String) {
        self.filter.word(word);
    }

    pub(super) fn into_cut(self) -> Cut {
        self.cut
    }

    /// The cursor after the item with the key `key`.
    pub(super) fn next(&self, key: [u64; N]) -> String {
        let of = (self.question, self.filter.args());
        Cursor::after((of.0, &of.1), &self.runs, &key, self.day).text()
    }

    /// Whether the page is a part of the answer: then a read finds the last period of the whole answer, which the
    /// `cite` line names, so every page of a walk has one line.
    pub(super) fn is_part(&self, has_next: bool) -> bool {
        has_next || self.key.is_some()
    }
}

/// The links of an answer to `question`, which `link` asks for.
pub(super) fn links(question: Question, link: Link) -> StatsLinks {
    StatsLinks {
        self_: link.path(),
        methods: question.methods(),
    }
}

/// The citation of the answer to `question` with `filter`, at `cut`.
pub(super) fn cite(
    cut: Cut,
    question: Question,
    filter: &Filter,
    oldest_run: Option<&str>,
    denominator: Denominator<'_>,
) -> Citation {
    let cite = cut.cite(&Cited {
        question,
        filter: &filter.words(),
        args: &filter.args(),
        oldest_run,
        denominator,
    });
    Citation { cut, cite }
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
        instead: question.instead(),
    }
}

/// The rows of `derived_state` of the tables `names`, and whether the role that they come from is off (`is_off`) and never
/// gave a row. No role is then to write one: every day that ended is closed, and no job comes to say so.
pub(super) async fn states(
    r: Reads<'_>,
    names: &[&[&str]],
    is_off: bool,
) -> Result<(BTreeMap<String, State>, bool), ReadError> {
    let names = names.concat();
    let sql = format!(
        "SELECT toString(tbl) AS tbl, done_ins, canon, canon_removed, kept_months, moved_months, \
         toBool(state = 'rebuilding') AS is_rebuilding, \
         toUnixTimestamp64Milli(updated) AS updated_ms FROM bigbrotr.derived_state FINAL WHERE derived_state.tbl IN ('{}')",
        names.join("', '")
    );
    let mut states: Vec<State> = r.rows("state of the statistics", &sql, &[]).await?;
    let holds_nothing = is_off && states.iter().all(|s| s.done_ins == 0);
    if holds_nothing {
        states = names.iter().map(|table| State::of_nothing(table)).collect();
    }
    let states = states.into_iter().map(|s| (s.tbl.clone(), s)).collect();
    Ok((states, holds_nothing))
}

/// The last insert day of daily tables, read once for all of them.
pub(super) struct Closed {
    done: Vec<(String, u16)>,
    /// The days without provenance.
    off: Vec<Days>,
}

impl Closed {
    /// The days of `tables`, and what tells whether a number over the tags of a kind is known, by one statement: a page
    /// of relays asks for both.
    pub(super) async fn of(r: Reads<'_>, tables: &[&str]) -> Result<(Closed, Periods), ReadError> {
        let off = r.within(r.q.unrecorded_days(r.rest)).await?;
        let sql = format!(
            "SELECT 'day', toString(tbl), toUInt64(done_ins), 0, 0 \
             FROM bigbrotr.derived_state FINAL WHERE tbl IN ('{}') UNION ALL {}",
            [tables, &WRITTEN].concat().join("', '"),
            Periods::SQL
        );
        let what = "last day of the tables and levels of the periods";
        let rows: Vec<PeriodRow> = r.rows(what, &sql, &[]).await?;
        let (days, periods): (Vec<_>, Vec<_>) =
            (rows.into_iter()).partition(|(source, ..)| source == "day");
        let done = (days.into_iter())
            .map(|(_, table, day, ..)| (table, u16::try_from(day).unwrap_or(u16::MAX)));
        let closed = Closed {
            done: done.collect(),
            off,
        };
        Ok((closed, r.q.periods_of(periods).await?))
    }

    /// The last insert day of `table`: that of the days that say what is recorded too, when some days have no
    /// provenance. `None` before the first closed day.
    pub(super) fn day(&self, table: &str) -> Option<u16> {
        let days = std::iter::once(table).chain(written(&self.off).iter().copied());
        let day = |table: &str| {
            let of = self.done.iter().find(|(name, _)| name == table);
            of.map_or(0, |(_, day)| *day)
        };
        days.map(day).min().filter(|day| *day > 0)
    }

    /// The months from `first` to `last` that are not recorded up to the insert day `day`, as `first_off` gives them.
    pub(super) async fn off(
        &self,
        r: Reads<'_>,
        months: (u32, u32),
        day: u16,
    ) -> Result<BTreeMap<u32, u16>, ReadError> {
        first_off(r, &self.off, months, day).await
    }

    /// Whether some insert day from `first` to `last` has no provenance.
    pub(super) fn is_off(&self, (first, last): (u16, u16)) -> bool {
        let mut off = self.off.iter();
        off.any(|(from, to)| *from <= last && first <= *to)
    }
}

/// The recorded months from `from` to `to` that `table`, one of the job of a month, holds by its SQL `month`, each with
/// the insert day of its run. A run replaces its month whole, so one row of a part has the day of all.
pub(super) async fn runs(
    r: Reads<'_>,
    (table, month): (&str, &str),
    (from, to): (u32, u32),
) -> Result<BTreeMap<u32, u16>, ReadError> {
    let sql = format!(
        "SELECT toUInt32({month}) AS yyyymm, max(as_of) FROM bigbrotr.{table} \
         WHERE {month} BETWEEN {from} AND {to} AND _part_offset = 0 GROUP BY yyyymm"
    );
    let runs: Vec<(u32, u16)> = r.rows("runs of a monthly table", &sql, &[]).await?;
    Ok(runs.into_iter().collect())
}

/// The tables that a question over sightings needs too when collect ran without provenance on the days `off`.
pub(super) fn written(off: &[Days]) -> &'static [&'static str] {
    if off.is_empty() { &[] } else { &WRITTEN }
}

/// Of the months from `from` to `to` each with an event that was first written up to the insert day `day` on one of
/// the days `off`, with the first such day: without provenance the event has no sighting, so the month is not recorded
/// (docs/spec/statistics.md#rules, rule 7).
pub(super) async fn first_off(
    r: Reads<'_>,
    off: &[Days],
    (from, to): (u32, u32),
    day: u16,
) -> Result<BTreeMap<u32, u16>, ReadError> {
    if off.is_empty() {
        return Ok(BTreeMap::new());
    }
    let sql = format!(
        "SELECT k.month, toUInt16(o.first) FROM (\
           SELECT DISTINCT toYYYYMM(day) AS month, \
                  multiIf(month < 202001, toDate(0), month >= 204001, toDate('2040-01-01'), toStartOfMonth(day)) AS seen \
           FROM bigbrotr.kind_day WHERE n > 0 AND ins <= {day} AND toYYYYMM(day) BETWEEN {from} AND {to}) AS k \
         INNER JOIN (SELECT month, min(ins) AS first FROM bigbrotr.seen_day \
                     WHERE events > 0 AND ins <= {day} AND {off} GROUP BY month) AS o ON o.month = k.seen",
        off = is_in("ins", off)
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

/// The cut at the end of the insert day `day` of an answer with the months of which `has` is true.
pub(super) async fn cut(
    r: Reads<'_>,
    day: u16,
    states: &BTreeMap<String, State>,
    has: impl Fn(u32) -> bool,
) -> Result<Cut, ReadError> {
    let end = format!("toDateTime64({}, 3, 'UTC')", (u32::from(day) + 1) * 86_400);
    let found: Vec<Ground> = r.rows("cut of the answer", &Ground::sql(&end), &[]).await?;
    let ground = found.into_iter().next().unwrap_or_default();
    let done = || states.values().filter(|s| s.done_ins > 0);
    let of_relays = || done().filter(|s| !NO_RELAY.contains(&s.tbl.as_str()));
    // the rows of `relay_reach` hold addresses, and its read puts them through the map of now
    let version = |s: &State| {
        if s.tbl == "relay_reach" {
            ground.canon
        } else {
            s.canon
        }
    };
    let canon = of_relays().map(version).min();
    let old = of_relays().flat_map(|s| s.moved_months.iter().copied());
    let old: BTreeSet<u32> = old.filter(|month| has(*month)).collect();
    let schema = migrations::list(Engine::ClickHouse).last();
    Ok(Cut {
        as_of: date(day.into()),
        source: r.q.source.clone(),
        canon: canon.or(done().map(|s| s.canon).min()).unwrap_or_default(),
        canon_old_months: old.into_iter().map(month_name).collect(),
        canon_removed: of_relays().filter_map(|s| s.canon_removed).min(),
        imports: ground.imports,
        config_hash: ground.config_hash,
        schema: schema.map_or(0, |m| m.version),
        software: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

/// The coverage of the months of a page.
pub(super) struct PageCoverage<T> {
    pub(super) months: Vec<T>,
    /// What the `cite` line says of the last month of the answer.
    pub(super) slot: Denominator<'static>,
    /// No month has its `weighted_share`: the weights of so many months do not fit the budget of the request. The count
    /// of the relays always does, so an answer over the whole past never goes without its denominators.
    pub(super) unweighed: bool,
}

impl<T> PageCoverage<T> {
    fn none() -> PageCoverage<T> {
        PageCoverage {
            months: Vec::new(),
            slot: Denominator::None,
            unweighed: false,
        }
    }

    /// The path `field` in `missing`, when there is no `weighted_share`.
    pub(super) fn missing(&self, field: &str) -> Option<(String, MissingWord)> {
        self.unweighed
            .then(|| (format!("{field}.weighted_share"), MissingWord::OverBudget))
    }
}

/// The coverage of the months `page` of a page, and what the `cite` line says of the month `last` of the answer.
pub(super) async fn of_months(
    r: Reads<'_>,
    page: BTreeSet<u32>,
    last: Option<u32>,
    day: u16,
) -> Result<PageCoverage<MonthCoverage>, ReadError> {
    let asked = asked(&page, last);
    if asked.is_empty() {
        return Ok(PageCoverage::none());
    }
    let weights: Vec<u32> = page.iter().copied().collect();
    let weights = Weights::IfTheyFit(&weights);
    let found = month_kindless_weighed(r.q, &asked, weights, day, r.rest).await?;
    let covered = |c: &MonthCoverage| (c.relays_covered, c.relays_collected);
    let last = last.map(|month| (month, month));
    Ok(split(asked, found, &page, last, covered))
}

/// `of_months` for months with a kind.
pub(super) async fn of_months_and_kinds(
    r: Reads<'_>,
    page: BTreeSet<(u32, u16)>,
    last: Option<(u32, u16)>,
    day: u16,
) -> Result<PageCoverage<MonthKindCoverage>, ReadError> {
    let asked = asked(&page, last);
    if asked.is_empty() {
        return Ok(PageCoverage::none());
    }
    let mut weights: Vec<u32> = page.iter().map(|(month, _)| *month).collect();
    weights.dedup();
    let weights = Weights::IfTheyFit(&weights);
    let found = month_weighed(r.q, &asked, weights, day, r.rest).await?;
    let covered = |c: &MonthKindCoverage| (c.relays_covered, c.relays_collected);
    let last = last.map(|of| (of, of.0));
    Ok(split(asked, found, &page, last, covered))
}

fn asked<K: Copy + Ord>(page: &BTreeSet<K>, last: Option<K>) -> Vec<K> {
    let mut asked = page.clone();
    asked.extend(last);
    asked.into_iter().collect()
}

/// `last`: the key that the `cite` line names, and its month.
fn split<K: Copy + Ord, T>(
    asked: Vec<K>,
    found: denominator::Denominators<T>,
    page: &BTreeSet<K>,
    last: Option<(K, u32)>,
    covered: impl Fn(&T) -> (u64, u64),
) -> PageCoverage<T> {
    let mut slot = Denominator::None;
    let mut months = Vec::new();
    for (key, found) in asked.into_iter().zip(found.of) {
        if let denominator::Denominator::Of(found) = found {
            if let Some((_, month)) = last.filter(|(last, _)| *last == key) {
                let (covered, collected) = covered(&found);
                slot = Denominator::Covered {
                    covered,
                    collected,
                    month: Some(month),
                };
            }
            if page.contains(&key) {
                months.push(found);
            }
        }
    }
    PageCoverage {
        unweighed: found.missing.is_some() && !months.is_empty(),
        months,
        slot,
    }
}

/// `Query::canonical`, inside the budget of the request.
pub(super) async fn canonical(r: Reads<'_>, url: &RelayUrl) -> Result<(u32, String), ReadError> {
    let found = r.rest.within(r.q.canonical(url, r.rest)).await;
    let found = found.map_err(|e| of_relay(e, url, r.rest.budget, vec![USE_SQL.to_owned()]));
    r.q.known(found).await
}

/// The refusal of one parameter of a question.
pub(super) fn bad(field: &str, reason: &str) -> ReadError {
    invalid(vec![ProblemField::new(field, reason.to_owned())])
}
