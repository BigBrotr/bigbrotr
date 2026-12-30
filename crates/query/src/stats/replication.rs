//! `stats replication`: the events of each month and kind by the relays that were seen holding them, from `replication`,
//! by those that still had them at the last audit or by their content groups, from `replication_month`.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    Compare, CompareParams, CountBy, Missing, Period, Question, Replication, ReplicationDoc,
    ReplicationFormat, ReplicationMeaning, ReplicationNumbers, ReplicationThen, ShownCoverage,
};

use bigbrotr_core::kinds::RESTRICTED;
use clickhouse::Row;
use serde::Deserialize;

use super::ask::{Filter, Paging, Range, first_day, kinds};
use super::compare::{Comparison, Value, ends, is_one_of};
use super::events::{Which, of_kinds, one_period};
use super::frame::{
    Frame, OF_PAIRS, Origin, Reads, Start, Tables, kept_months, of_months_and_kinds,
};
use super::groups::{Sort, among};
use crate::cost::answered;
use crate::denominator::{month_name, month_of};
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const SEEN: Tables = Tables {
    needed: &["replication"],
    daily: &["coverage_month", "relay_day"],
    monthly: &[],
    by_run: None,
    origin: Origin::Sightings,
};
const OF_A_RUN: Tables = Tables {
    needed: &["replication_month"],
    daily: &["coverage_month", "relay_day"],
    monthly: &[],
    by_run: Some(OF_PAIRS),
    origin: Origin::Sightings,
};

#[derive(Clone, Debug)]
pub struct ReplicationAsk {
    pub range: Range,
    /// Empty: every kind.
    pub kinds: Vec<u16>,
    pub count_by: CountBy,
    pub sort: Sort,
    pub compare: Option<Compare>,
    /// An insert day, days since 1970-01-01; only with `SeenAtAnyTime`.
    pub as_of: Option<u16>,
}

impl Default for ReplicationAsk {
    fn default() -> ReplicationAsk {
        ReplicationAsk {
            range: Range::default(),
            kinds: Vec::new(),
            count_by: CountBy::SeenAtAnyTime,
            sort: Sort::Start,
            compare: None,
            as_of: None,
        }
    }
}

/// The count of `replication_month`; `None`: the one of `replication`.
fn counted(count_by: CountBy) -> Option<&'static str> {
    match count_by {
        CountBy::SeenAtAnyTime => None,
        CountBy::HeldAtLastAudit => Some("held_at_last_audit"),
        CountBy::ContentGroups => Some("content_groups"),
    }
}

/// The events of a month and kind by the relays, or the content groups, that held them.
#[derive(Row, Deserialize)]
struct Histogram {
    month: u32,
    kind: u16,
    buckets: Vec<(u32, u64)>,
    /// The last insert day in the rows.
    as_of: u16,
}

impl Histogram {
    fn events(&self) -> u64 {
        self.buckets.iter().map(|(_, events)| events).sum()
    }

    /// The numbers, and the share that stands for the question.
    fn numbers(&self) -> Option<(ReplicationNumbers, Value)> {
        let numbers = ReplicationNumbers::of(&self.buckets.iter().copied().collect())?;
        let of = numbers.one_relay_share;
        let as_of = self.as_of;
        Some((numbers, Value { of, as_of }))
    }
}

/// The events of each month and kind by the number of relays that held them, the oldest month first or the most events.
pub async fn replication(
    q: &Query,
    ask: &ReplicationAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<ReplicationDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let kinds = kinds(&ask.kinds)?;
        let mut filter = Filter::new(Period::Month);
        filter.range(&ask.range);
        filter.kinds(&kinds);
        let (table, tables) = match counted(ask.count_by) {
            None => ("replication", &SEEN),
            Some(word) => {
                filter.word(format!("count_by {word}"));
                filter.arg("count_by", word);
                ("replication_month", &OF_A_RUN)
            }
        };
        filter.sort(ask.sort);
        filter.compare(ask.compare);
        if ask.sort == Sort::Events {
            one_period(&ask.range, Period::Month)?;
        }

        let r = Reads::new(q, budget);
        let question = Question::Replication(ask.count_by);
        let start = Start::Page(ask.as_of, page);
        let frame: Frame<2> = Frame::open(r, question, filter, tables, start).await?;
        let which = Which::Page(frame.key, frame.limit + 1);
        let read =
            async |which| histograms(r, ask.count_by, &frame, &kinds, (which, ask.sort)).await;
        let mut found = read(which).await?;
        let has_next = found.len() > frame.limit;
        found.truncate(frame.limit);
        let next = found.last().filter(|_| has_next);
        let next = next.map(|h| {
            let first = match ask.sort {
                Sort::Start => h.month.into(),
                Sort::Events => h.events(),
            };
            frame.next([first, h.kind.into()])
        });
        // the first kind of the last month
        let last = if frame.is_part(has_next) {
            read(Which::Last).await?.first().map(|h| (h.month, h.kind))
        } else {
            let month = found.last().map(|h| h.month);
            let of_month = found.iter().filter(|h| Some(h.month) == month);
            of_month.map(|h| (h.month, h.kind)).min()
        };
        let comparison = Comparison::of(ask.compare, Period::Month);
        let page = found.iter().map(|h| (first_day(h.month), h.kind));
        let keys = comparison.map_or(Vec::new(), |c| c.others(page));
        let others = if keys.is_empty() {
            Vec::new()
        } else {
            read(Which::Of(&keys)).await?
        };
        let page = found.iter().map(|h| (h.month, h.kind));
        let page = page.chain(keys.iter().map(|(start, kind)| (month_of(*start), *kind)));
        let coverage = of_months_and_kinds(r, page.collect(), last, frame.day).await?;

        let runs = found.iter().chain(&others).map(|h| (h.month, h.as_of));
        let runs: BTreeMap<u32, u16> = runs.collect();
        let then = others.iter().filter_map(|h| {
            let (numbers, value) = h.numbers()?;
            let then = ReplicationThen {
                month: month_name(h.month),
                as_of: date(h.as_of.into()),
                numbers,
            };
            Some(((first_day(h.month), h.kind), (value, then)))
        });
        let then = then.collect();
        let items = found.iter().filter_map(|h| {
            let (numbers, value) = h.numbers()?;
            let covered = |start| {
                let month = month_name(month_of(start));
                let mut months = coverage.months.iter();
                let of = months.find(|c| c.kind == h.kind && c.month == month)?;
                Some(ShownCoverage {
                    relays_covered: of.relays_covered,
                    relays_collected: of.relays_collected,
                    low_coverage: of.low_coverage,
                })
            };
            Some(Replication {
                month: month_name(h.month),
                as_of: date(h.as_of.into()),
                kind: h.kind,
                numbers,
                against: comparison
                    .map(|c| c.against(((first_day(h.month), h.kind), value), &then, covered)),
            })
        });
        let mut missing = Missing::default();
        missing.0.extend(coverage.missing("coverage"));
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(ReplicationDoc {
            format: ReplicationFormat::V1,
            meaning: ReplicationMeaning::Sentence,
            params: CompareParams {
                compare: ask.compare,
            },
            range: frame.range(),
            count_by: ask.count_by,
            not_recorded: frame.months_not_recorded(),
            items: frame.known(q, items.collect(), ("items", &kinds), &mut missing)?,
            skipped_kinds: q.skipped_of(&kinds),
            left_out_kinds: among(&RESTRICTED, &kinds),
            coverage: coverage.months,
            missing,
            complete,
            kept: kept_months(frame.kept(table, &runs)),
            citation: frame.citation(coverage.slot),
            page,
        })
    })
    .await
}

/// The histograms of `which` in the months of `frame` and of `kinds`, a page in the order of `sort`, else by month and
/// kind. A histogram comes whole, so no page cuts one in two.
async fn histograms(
    r: Reads<'_>,
    count_by: CountBy,
    frame: &Frame<2>,
    kinds: &[u16],
    (which, sort): (Which<'_, 2>, Sort),
) -> Result<Vec<Histogram>, ReadError> {
    let (from, to) = match which {
        Which::Of(keys) => {
            let (from, to) = ends(keys);
            (month_of(from), month_of(to))
        }
        _ => frame.months,
    };
    let cut = frame.day;
    // the rows of `replication` are changes of a bucket, those of `replication_month` the slices of its month
    let (events, day, table, rows) = match counted(count_by) {
        None => (
            "toUInt64(sum(delta))",
            format!("toUInt16({cut})"),
            "replication FINAL",
            format!("ins <= {cut}"),
        ),
        Some(word) => (
            "sum(n)",
            "max(as_of)".to_owned(),
            "replication_month",
            format!("count_by = '{word}'"),
        ),
    };
    let (key, behind, order, limit) = match (which, sort) {
        (Which::Last, _) => (None, None, "month DESC", 1),
        (Which::Of(keys), _) => {
            let is_asked = is_one_of("(month, kind)", keys, month_of);
            (Some(is_asked), None, "month", keys.len())
        }
        (Which::Page(after, limit), Sort::Start) => {
            let key = after.map(|[month, kind]| format!(" AND (month, kind) > ({month}, {kind})"));
            (key, None, "month", limit)
        }
        (Which::Page(after, limit), Sort::Events) => {
            let behind = after.map(|[n, kind]| {
                format!(" HAVING sum(events) < {n} OR sum(events) = {n} AND kind > {kind}")
            });
            (None, behind, "sum(events) DESC", limit)
        }
    };
    let (key, behind) = (key.unwrap_or_default(), behind.unwrap_or_default());
    let sql = format!(
        "SELECT month, kind, groupArray((k, events)) AS buckets, max(day) AS as_of FROM (\
           SELECT month, kind, k, {events} AS events, {day} AS day FROM bigbrotr.{table} \
           WHERE {rows} AND month BETWEEN {from} AND {to}{recorded}{of}{key} \
           GROUP BY month, kind, k HAVING events > 0) \
         GROUP BY month, kind{behind} ORDER BY {order}, kind LIMIT {limit}",
        recorded = frame.recorded("month"),
        of = of_kinds(kinds),
    );
    r.rows("relays per event by month and kind", &sql, &[])
        .await
}
