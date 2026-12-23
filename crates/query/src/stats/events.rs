//! `stats events`: events per day or month and kind, from `kind_day`.

use bigbrotr_core::doc::{
    EventsMeaning, EventsPerPeriod, Missing, Period, PeriodParams, Question, StatsEventsDoc,
    StatsEventsFormat, StatsPage,
};

use super::ask::{Filter, Paging, Range, kinds};
use super::frame::{Frame, Reads, Start, Tables, bad, of_months};
use crate::denominator::month_of;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["kind_day"],
    daily: &["coverage_month", "relay_day"],
    monthly: &[],
    by_run: false,
    sightings: false,
};

#[derive(Clone, Debug, Default)]
pub struct EventsAsk {
    pub range: Range,
    /// Empty: every kind.
    pub kinds: Vec<u16>,
    /// `Day` or `Month`; `None` is `Day`.
    pub period: Option<Period>,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// The events of each period and kind, the oldest period first.
pub async fn events(
    q: &Query,
    ask: &EventsAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<StatsEventsDoc, ReadError> {
    ask.range.check()?;
    let kinds = kinds(&ask.kinds)?;
    let period = ask.period.unwrap_or(Period::Day);
    let mut filter = Filter::default();
    let start = match period {
        Period::Day => {
            filter.arg("--period", "day");
            "day"
        }
        Period::Month => {
            filter.arg("--period", "month");
            "toStartOfMonth(day)"
        }
        Period::Week => return Err(bad("period", "not day or month")),
    };
    filter.range(&ask.range);
    filter.kinds(&kinds);
    if period == Period::Month {
        filter.word("period month".to_owned());
    }

    let r = Reads::new(q, budget);
    let start_of = Start::Page(ask.as_of, page);
    let asked = (filter, &ask.range);
    let frame: Frame<2> = Frame::open(r, Question::Events, asked, &TABLES, start_of).await?;
    let days = ask.range.days(frame.day);
    let which = Which::Page(frame.key, frame.limit + 1);
    let mut found = per_kind(r, start, days, &kinds, frame.day, which).await?;
    let has_next = found.len() > frame.limit;
    found.truncate(frame.limit);
    let next = found.last().filter(|_| has_next);
    let next = next.map(|e| frame.next([e.start.into(), e.kind.into()]));
    let last = if frame.is_part(has_next) {
        let last = per_kind(r, start, days, &kinds, frame.day, Which::Last).await?;
        last.first().map(|e| month_of(e.start))
    } else {
        found.last().map(|e| month_of(e.start))
    };
    let months = found.iter().map(|e| month_of(e.start)).collect();
    let (coverage, denominator) = of_months(r, months, last, frame.day).await?;

    let items = found.into_iter().map(|e| EventsPerPeriod {
        start: date(e.start.into()),
        kind: e.kind,
        events: e.events,
        content_bytes: e.bytes,
    });
    let mut missing = Missing::default();
    Ok(StatsEventsDoc {
        format: StatsEventsFormat::V1,
        meaning: EventsMeaning::Sentence,
        params: PeriodParams { period },
        items: frame.known(q, items.collect(), ("items", &kinds), &mut missing),
        coverage,
        missing,
        complete: frame.complete(),
        citation: frame.citation(denominator),
        page: StatsPage {
            next,
            plan: "stats.events".to_owned(),
        },
    })
}

/// The events of one kind in one period.
pub(super) struct PerKind {
    /// The first day of the period.
    pub(super) start: u16,
    pub(super) kind: u16,
    pub(super) events: u64,
    pub(super) bytes: u64,
}

/// Which rows of an ordered answer a read gives.
#[derive(Clone, Copy)]
pub(super) enum Which<const N: usize> {
    /// At most so many after the key.
    Page(Option<[u32; N]>, usize),
    /// The first one of the last period.
    Last,
}

/// The events of `kinds` (none: of every kind) at the end of the insert day `cut`, in the periods whose first day `start`
/// is one of `days`, by period and kind. `start` is SQL over `day`.
pub(super) async fn per_kind(
    r: Reads<'_>,
    start: &str,
    (from, to): (u16, u16),
    kinds: &[u16],
    cut: u16,
    which: Which<2>,
) -> Result<Vec<PerKind>, ReadError> {
    let (key, order, limit) = match which {
        Which::Page(Some([start, kind]), limit) => {
            let key = format!(" AND (start, kind) > ({start}, {kind})");
            (key, "start", limit)
        }
        Which::Page(None, limit) => (String::new(), "start", limit),
        Which::Last => (String::new(), "start DESC", 1),
    };
    let sql = format!(
        "SELECT toUInt16({start}) AS start, kind, sum(n) AS events, sum(bytes) FROM bigbrotr.kind_day FINAL \
         WHERE ins <= {cut} AND day >= toDate({from}) AND start BETWEEN {from} AND {to}{of}{key} \
         GROUP BY start, kind HAVING events > 0 ORDER BY {order}, kind LIMIT {limit}",
        of = of_kinds(kinds),
    );
    let rows: Vec<(u16, u16, u64, u64)> = r.rows("events per period and kind", &sql, &[]).await?;
    let row = |(start, kind, events, bytes)| PerKind {
        start,
        kind,
        events,
        bytes,
    };
    Ok(rows.into_iter().map(row).collect())
}

/// ` AND kind IN (1, 7)`; nothing for every kind.
pub(super) fn of_kinds(kinds: &[u16]) -> String {
    if kinds.is_empty() {
        return String::new();
    }
    let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
    format!(" AND kind IN ({})", kinds.join(", "))
}
