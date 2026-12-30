//! `stats summary`: the headline numbers as this installation showed them (docs/spec/api.md#res-stats-summary), from
//! `headline_log`. The log has some rows for each insert day, so a request reads it once and whole, up to its cut.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    AvailableDays, Change, Compare, Compared, Complete, Cost, Denominator, Grain, Headline,
    Missing, MissingWord, Moved, Number, Period, Question, Shown, ShownCoverage, StatsPage,
    StatsSummaryDoc, StatsSummaryFormat, SummaryItem, SummaryLinks, SummaryMeaning, SummaryParams,
    questions_of_the_build,
};
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, first_day};
use super::compare::other;
use super::cursor::Cursor;
use super::frame::{Origin, Reads, cite, cut, links, states};
use crate::cost::answered;
use crate::denominator::{month_name, month_of};
use crate::doors::rows;
use crate::error::date;
use crate::failed;
use crate::provenance::Days;
use crate::{Budget, Query, ReadError};

/// A value that moved by this many percent of itself or more is a revision (start value).
const REVISED: f64 = 1.0;
/// Two shares of covered relays that differ by more points than this are two coverages (start value).
const COVERAGE: u8 = 5;
/// A revision is read against the cut of so many days before.
const DAYS: u16 = 7;
/// The periods of a series at most.
const SERIES: usize = 13;
/// The days from the first one of the last ended month to the newest insert day, at most.
const BACK: u16 = 62;

/// The tables of the headlines that say which relay map and which days the numbers are of.
const TABLES: [&str; 3] = ["coverage_month", "kind_day", "replication"];

#[derive(Clone, Debug, Default)]
pub struct SummaryAsk {
    /// Empty: every headline.
    pub names: Vec<Headline>,
    pub range: Range,
    /// An insert day, days since 1970-01-01: the log up to it.
    pub as_of: Option<u16>,
}

/// The kinds that a headline counts alone; none for every kind.
fn kinds(name: Headline) -> &'static [u16] {
    match name {
        Headline::AuthorsNoteMonth | Headline::OneRelayShare | Headline::RelaysP50 => &[1],
        _ => &[],
    }
}

/// Whether the headline counts the relays that events arrived from.
fn counts_arrivals(name: Headline) -> bool {
    use Headline::{OneRelayShare, Relays90, RelaysHalf, RelaysMonth, RelaysP50};
    matches!(
        name,
        RelaysMonth | RelaysHalf | Relays90 | OneRelayShare | RelaysP50
    )
}

/// The headline numbers of each period, as shown first and as shown last.
pub async fn summary(
    q: &Query,
    ask: &SummaryAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<StatsSummaryDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let limit = rows(page.limit)?;
        let mut names = ask.names.clone();
        names.sort_unstable();
        names.dedup();
        let mut filter = Filter::new(Period::Month);
        if !names.is_empty() {
            let words: Vec<&str> = names.iter().map(|name| name.as_str()).collect();
            filter.word(words.join(", "));
            filter.arg("name", &words.join(","));
        }
        filter.range(&ask.range);

        let cursor = page.after.map(Cursor::read).transpose()?;
        let of_filter = |c: Cursor| c.of::<2>(Question::Summary, &filter.args(), &BTreeMap::new());
        let (after, page_day) = cursor.map(of_filter).transpose()?.unzip();
        let r = Reads::new(q, budget);
        let (states, _) = states(r, &[&TABLES], !q.collect.runs).await?;
        let done = states.get("kind_day").map_or(0, |state| state.done_ins);
        if done == 0 {
            return Err(r.no_statistics(&["kind_day"]).await);
        }
        let (first, newest) = days(r).await?.unwrap_or((done, done));
        let day = match (page_day, ask.as_of) {
            (Some(page), Some(day)) if page != day => return Err(ReadError::CursorFilterMismatch),
            (Some(page), _) if !(first..=newest).contains(&page) => {
                return Err(ReadError::CursorFilterMismatch);
            }
            (Some(page), _) => page,
            (None, Some(day)) if !(first..=newest).contains(&day) => {
                return Err(ReadError::CutNotKept {
                    as_of: date(day.into()),
                    available: Some(AvailableDays {
                        from: date(first.into()),
                        to: date(newest.into()),
                        month_ends: Vec::new(),
                    }),
                    instead: Question::Summary.instead(),
                });
            }
            (None, day) => day.unwrap_or(newest),
        };
        let log = Log::read(r, day).await?;
        let failed = q.failed(r.rest).await;

        let range = ask.range.with_its_start(Period::Month, day);
        let (from, to) = range.days(day);
        let is_whole = !ask.range.since.is_named() && ask.range.until.is_none();
        let after = after.map(|[name, start]| (name, start));
        let is_asked = |row: &&Entry| {
            let of_period = match row.start {
                // a total has no period, also when a removal gave it a first month
                _ if row.name.grain() == Grain::Whole => is_whole,
                None => false,
                Some(start) => (from..=to).contains(&start),
            };
            of_period && (names.is_empty() || names.contains(&row.name))
        };
        let mut asked: Vec<&Entry> = log
            .entries
            .iter()
            .filter(is_asked)
            .filter(|row| after.is_none_or(|after| row.key() > after))
            .take(limit + 1)
            .collect();
        let has_next = asked.len() > limit;
        asked.truncate(limit);
        let key = asked.last().filter(|_| has_next).map(|row| row.key());
        let next = key.map(|(name, start)| {
            let of = (Question::Summary, &*filter.args());
            Cursor::after(of, &BTreeMap::new(), &[name, start], day).text()
        });
        let items = asked.into_iter().map(|row| log.item(row)).collect();
        let is_named = |name: &Headline| {
            (names.is_empty() || names.contains(name)) && (is_whole || name.grain() != Grain::Whole)
        };
        // An older cut is one of a past day, which gets no more headlines.
        let missing = match day == newest {
            true => log.missing(r).await?.into_iter(),
            false => Vec::new().into_iter(),
        };
        let missing = missing.filter(|(name, word)| {
            let will_come = *word != MissingWord::NotYet || comes(*name, (from, to), day);
            is_named(name) && will_come
        });
        let missing = missing.map(|(name, word)| (name.as_str().to_owned(), word));
        let missing = Missing(missing.chain(failed::not_read(failed.as_ref())).collect());
        // The log keeps the number of its day, whatever map came later.
        let cut = cut(r, day, &states, |_| false).await?;
        let link = filter.link(Question::Summary);
        let link = link.with("as_of", &date(day.into()));
        let link = link.page(page.limit.into(), page.after);
        Ok(StatsSummaryDoc {
            format: StatsSummaryFormat::V1,
            meaning: SummaryMeaning::Sentence,
            params: SummaryParams {
                name: (!names.is_empty()).then_some(names),
                revised_share: REVISED / 100.0,
                coverage_fell_share: f64::from(COVERAGE) / 100.0,
            },
            range: filter.answer_range(Question::Summary, range, day),
            changes: log.changes(),
            unknown_names: log.unknown,
            items,
            missing,
            complete: Complete {
                complete_to: date(newest.into()),
                rebuilding: None,
                failed: failed.and_then(|failed| {
                    failed::of(&failed, |table| states.contains_key(table), None).cloned()
                }),
            },
            citation: cite(
                cut,
                Question::Summary,
                // the insert day gives it again, and a start leaves out the totals
                &filter,
                None,
                Denominator::None,
            ),
            page: StatsPage {
                next,
                plan: "stats.summary".to_owned(),
                cost: Cost::default(),
                links: links(Question::Summary, link),
            },
        })
    })
    .await
}

/// The first and the last insert day of the log; `None` for an empty one.
async fn days(r: Reads<'_>) -> Result<Option<(u16, u16)>, ReadError> {
    let sql =
        "SELECT toUInt16(min(insert_day)), toUInt16(max(insert_day)) FROM bigbrotr.headline_log";
    let found: Vec<(u16, u16)> = r.rows("days of the headline log", sql, &[]).await?;
    Ok(found.first().copied().filter(|(first, _)| *first > 0))
}

/// The log up to an insert day.
pub(super) struct Log {
    /// By headline, then by period.
    entries: Vec<Entry>,
    /// The names that are no headline of this build, each once.
    unknown: Vec<String>,
}

/// A headline in one period.
pub(super) struct Entry {
    name: Headline,
    /// The first day of the period; `None` for all time.
    start: Option<u16>,
    first: (f64, u16),
    last: (f64, u16),
    /// The value at the cut 7 days before the newest one, when the period has a newer one too.
    before: Option<(f64, u16)>,
    coverage: Option<ShownCoverage>,
}

/// The rows of one name and start.
#[derive(Row, Deserialize)]
struct Logged {
    name: String,
    start: u16,
    first_day: u16,
    first: f64,
    last_day: u16,
    last: f64,
    before_day: u16,
    before: f64,
    covered: u32,
    collected: u32,
    is_low: bool,
}

impl Entry {
    /// Its place in the answer: the headline, then the period.
    fn key(&self) -> (u64, u64) {
        let place = Headline::ALL.iter().position(|name| *name == self.name);
        let place = place.and_then(|i| u64::try_from(i).ok());
        (place.unwrap_or(u64::MAX), self.start.map_or(0, u64::from))
    }
}

impl Log {
    /// The rows up to the insert day `day`: one read of the table.
    pub(super) async fn read(r: Reads<'_>, day: u16) -> Result<Log, ReadError> {
        let before = day.saturating_sub(DAYS);
        let sql = format!(
            "SELECT toString(name) AS name, toUInt16(start) AS start, \
                    toUInt16(min(insert_day)) AS first_day, argMin(value, insert_day) AS first, \
                    toUInt16(max(insert_day)) AS last_day, argMax(value, insert_day) AS last, \
                    toUInt16(maxIf(insert_day, insert_day <= toDate({before}))) AS before_day, \
                    argMaxIf(value, insert_day, insert_day <= toDate({before})) AS before, \
                    argMax(relays_covered, insert_day) AS covered, argMax(relays_collected, insert_day) AS collected, \
                    toBool(argMax(low_coverage, insert_day)) AS is_low \
             FROM bigbrotr.headline_log AS l FINAL WHERE l.insert_day <= toDate({day}) GROUP BY l.name, l.start"
        );
        let found: Vec<Logged> = r.rows("headline log", &sql, &[]).await?;
        Ok(Log::of(found, before))
    }

    /// `before`: the insert day 7 days before the cut.
    fn of(found: Vec<Logged>, before: u16) -> Log {
        let mut entries: Vec<Entry> = Vec::new();
        let mut unknown = BTreeSet::new();
        for row in found {
            let name = Headline::ALL.iter().find(|n| n.as_str() == row.name);
            let Some(name) = name.copied() else {
                // a name of another build has no unit, no period and no place in the list
                unknown.insert(row.name);
                continue;
            };
            let is_whole = name.grain() == Grain::Whole;
            let entry = Entry {
                name,
                start: (!is_whole || row.start > 0).then_some(row.start),
                first: (row.first, row.first_day),
                last: (row.last, row.last_day),
                before: (row.before_day > 0 && row.last_day > before)
                    .then_some((row.before, row.before_day)),
                coverage: (row.collected > 0).then_some(ShownCoverage {
                    relays_covered: row.covered.into(),
                    relays_collected: row.collected.into(),
                    low_coverage: row.is_low,
                }),
            };
            // a removal moves the `start` of a total of authors: the rows of one headline of all time are one item
            let same = entries.iter_mut().find(|e| is_whole && e.name == name);
            match same {
                None => entries.push(entry),
                Some(whole) => {
                    let first = if entry.first.1 < whole.first.1 {
                        entry.first
                    } else {
                        whole.first
                    };
                    if entry.last.1 > whole.last.1 {
                        *whole = entry;
                    }
                    whole.first = first;
                }
            }
        }
        entries.sort_by_key(Entry::key);
        let unknown = unknown.into_iter().collect();
        Log { entries, unknown }
    }

    /// The headlines that the newest day of the log, which was read up to it, does not have, each with the word for it:
    /// the log has no row of one, or its newest row is of a day before. One that had its turn at that day, whose events
    /// come here and whose arrivals were recorded, has no event in its periods and no word.
    pub(super) async fn missing(
        &self,
        r: Reads<'_>,
    ) -> Result<Vec<(Headline, MissingWord)>, ReadError> {
        let newest = self.entries.iter().map(|entry| entry.last.1).max();
        let last = |name: Headline| self.newest(name).map(|entry| entry.last.1);
        let lacks = |name: &Headline| last(*name).is_none() || last(*name) < newest;
        let lacking: Vec<Headline> = Headline::ALL.iter().copied().filter(lacks).collect();
        if lacking.is_empty() {
            return Ok(Vec::new());
        }
        let turns = r.within(async { Ok(r.q.coordination.lock().await.headlines().await?) });
        let turns = turns.await?;
        // Once the job of a later day began, no name gets a row of this day any more.
        let is_open = newest.is_some_and(|day| turns.day == i32::from(day));
        let had_its_turn = |name: Headline| turns.written.contains(name.as_str());
        let has_census = !Origin::Census.is_off(r).await?;
        let is_of_days = |name: &Headline| counts_arrivals(*name) && had_its_turn(*name);
        let off = match lacking.iter().any(is_of_days) {
            true => r.within(r.q.unrecorded_days(r.rest)).await?,
            false => Vec::new(),
        };
        let day = u16::try_from(turns.day).unwrap_or(0);
        let is_off = |(first, last): &Days| *first <= day && *last >= day.saturating_sub(BACK);
        let word = |name: Headline| match name {
            Headline::RelaysAnswered if !has_census => Some(MissingWord::NotMeasured),
            _ if name != Headline::RelaysAnswered && r.q.never_collects(kinds(name)) => {
                Some(MissingWord::NotCollected)
            }
            _ if !had_its_turn(name) => {
                (is_open || last(name).is_none()).then_some(MissingWord::NotYet)
            }
            Headline::EventsOnRelaysTotal => Some(MissingWord::NotRecorded),
            _ => (counts_arrivals(name) && off.iter().any(is_off))
                .then_some(MissingWord::NotRecorded),
        };
        let lacking = lacking.into_iter();
        Ok(lacking
            .filter_map(|name| Some((name, word(name)?)))
            .collect())
    }

    /// The periods of `name`, the oldest first.
    fn of_name(&self, name: Headline) -> impl DoubleEndedIterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.name == name)
    }

    /// The entry of the newest period of `name`.
    pub(super) fn newest(&self, name: Headline) -> Option<&Entry> {
        self.of_name(name).next_back()
    }

    /// The entry of the period before that of `entry`.
    fn period_before(&self, entry: &Entry) -> Option<&Entry> {
        let start = before(entry.name.grain(), entry.start?)?;
        self.of_name(entry.name).find(|e| e.start == Some(start))
    }

    /// The `last` values of the newest periods of `name`, the oldest first.
    pub(super) fn series(&self, name: Headline) -> Vec<Option<Number>> {
        let of: BTreeMap<u16, f64> = self
            .of_name(name)
            .filter_map(|e| Some((e.start?, e.last.0)))
            .collect();
        let oldest = of.keys().next().copied();
        let mut series = Vec::new();
        let mut start = of.keys().next_back().copied();
        while let Some(at) = start.filter(|at| series.len() < SERIES && Some(*at) >= oldest) {
            series.push(of.get(&at).copied().map(Number));
            start = before(name.grain(), at);
        }
        // the oldest one of 13 periods can be one that the log does not hold
        while series.last() == Some(&None) {
            series.pop();
        }
        series.reverse();
        series
    }

    /// The item of `entry`.
    pub(super) fn item(&self, entry: &Entry) -> SummaryItem {
        let shown = |(value, day): (f64, u16)| Shown {
            value: Number(value),
            as_of: date(day.into()),
        };
        let before = self.period_before(entry);
        SummaryItem {
            name: entry.name,
            start: entry.start.map(|start| date(start.into())),
            unit: entry.name.unit(),
            first: shown(entry.first),
            last: shown(entry.last),
            compared: before.and_then(|b| {
                Some(Compared {
                    start: date(b.start?.into()),
                    value: Number(b.last.0),
                })
            }),
            change: before.and_then(|b| relative(b.last.0, entry.last.0)),
            coverage_changed: before
                .and_then(|b| Some(coverage_changed(&b.coverage?, &entry.coverage?))),
            coverage: entry.coverage,
            links: SummaryLinks {
                now: entry.start.and_then(|start| now(entry.name, start)),
            },
        }
    }

    /// What moved behind the newest numbers, the newest first.
    fn changes(&self) -> Vec<Change> {
        let shown = |value: f64, day: u16| Shown {
            value: Number(value),
            as_of: date(day.into()),
        };
        let revised = self.entries.iter().filter_map(|e| {
            let (before, start) = (e.before?, e.start?);
            let is_whole = e.name.grain() == Grain::Whole;
            // as percents, so that a change of exactly 1% of a count is one
            let moved = (e.last.0 - before.0).abs() * 100.0 >= before.0.abs() * REVISED;
            (!is_whole && moved && e.last.0 != before.0).then(|| Change {
                what: Moved::Revised,
                name: Some(e.name),
                start: date(start.into()),
                before: shown(before.0, before.1),
                last: shown(e.last.0, e.last.1),
            })
        });
        let mut changes: Vec<Change> = revised.collect();
        changes.extend(self.coverage_fell());
        changes.sort_by(|a, b| (&b.last.as_of, &b.start).cmp(&(&a.last.as_of, &a.start)));
        changes
    }

    /// The covered relays of the last ended month against those of the month before. The coverage of a month is the same
    /// in each of its headlines at one cut.
    fn coverage_fell(&self) -> Option<Change> {
        let of_months = || {
            let monthly = self.entries.iter();
            let monthly = monthly.filter(|e| e.name.grain() == Grain::Month);
            monthly.filter_map(|e| Some((e.start?, e.last.1, e.coverage?)))
        };
        let (start, day, last) = of_months().max_by_key(|(start, day, _)| (*start, *day))?;
        let month = before(Grain::Month, start)?;
        let (_, day_before, before) = of_months()
            .filter(|(start, _, _)| *start == month)
            .max_by_key(|(_, day, _)| *day)?;
        is_below(&last, &before).then(|| Change {
            what: Moved::CoverageFell,
            name: None,
            start: date(start.into()),
            before: Shown {
                value: Number(share(&before)),
                as_of: date(day_before.into()),
            },
            last: Shown {
                value: Number(share(&last)),
                as_of: date(day.into()),
            },
        })
    }
}

/// Whether the job of the insert day `day` writes `name` for a period of `from..=to`: it writes the last one that has ended
/// and the one before it (docs/spec/statistics.md#headline-log).
fn comes(name: Headline, (from, to): (u16, u16), day: u16) -> bool {
    let grain = name.grain();
    let last = match grain {
        Grain::Whole => return true,
        Grain::Day => Some(day),
        // 1970-01-01 was a Thursday, and a week begins on Monday
        Grain::Week => before(grain, day.saturating_sub((day + 3) % 7)),
        Grain::Month => before(grain, first_day(month_of(day))),
    };
    let periods = [last, last.and_then(|last| before(grain, last))];
    let mut periods = periods.into_iter().flatten();
    periods.any(|start| (from..=to).contains(&start))
}

/// The first day of the period before the one that begins on `start`.
fn before(grain: Grain, start: u16) -> Option<u16> {
    let period = match grain {
        Grain::Whole => return None,
        Grain::Day => Period::Day,
        Grain::Week => Period::Week,
        Grain::Month => Period::Month,
    };
    other(Compare::Previous, period, start)
}

/// The relative change from `before` to `now`; `None` from 0.
pub(super) fn relative(before: f64, now: f64) -> Option<f64> {
    (before != 0.0).then(|| (now - before) / before)
}

/// Both counts are of relays, far below 2^53.
#[allow(clippy::as_conversions)]
fn share(c: &ShownCoverage) -> f64 {
    c.relays_covered as f64 / (c.relays_collected as f64).max(1.0)
}

/// Whether the share of covered relays of `a` is more than `COVERAGE` points under that of `b`, in whole numbers: a
/// difference of exactly these points is none.
fn is_below(a: &ShownCoverage, b: &ShownCoverage) -> bool {
    let [of_a, of_b] = [a, b].map(|c| u128::from(c.relays_collected));
    let [a, b] = [a, b].map(|c| u128::from(c.relays_covered));
    100 * b * of_a > 100 * a * of_b + u128::from(COVERAGE) * of_a * of_b
}

/// Whether a change between two periods can be that of the collector.
pub(super) fn coverage_changed(a: &ShownCoverage, b: &ShownCoverage) -> bool {
    a.low_coverage || b.low_coverage || is_below(a, b) || is_below(b, a)
}

/// The request whose one item holds the number of `name` for the period that begins on `start`.
fn now(name: Headline, start: u16) -> Option<String> {
    let mut of = questions_of_the_build().filter_map(|(_, built)| Some((built, built.headline?)));
    let (built, (_, args)) = of.find(|(_, (headline, _))| *headline == name)?;
    let args: Vec<String> = args.iter().map(|(k, v)| format!("{k}={v}")).collect();
    Some(format!(
        "/v1/stats/{}?{}&month={}",
        built.question.word(),
        args.join("&"),
        month_name(month_of(start))
    ))
}
