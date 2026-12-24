//! `stats events`: events per day or month and group of kinds, from `kind_day`.

use bigbrotr_core::doc::{
    Cut, EventsMeaning, EventsParams, EventsPerPeriod, GroupBy, Missing, Period, Question,
    StatsEventsDoc, StatsEventsFormat, StatsPage,
};
use bigbrotr_core::kinds::RESTRICTED;

use super::ask::{Filter, Paging, Range};
use super::frame::{Frame, Origin, Reads, Start, Tables, bad, of_months};
use super::groups::{Groups, GroupsAsk, Sort};
use crate::denominator::month_of;
use crate::error::date;
use crate::{Budget, Query, ReadError};

pub(super) const TABLES: Tables = Tables {
    needed: &["kind_day"],
    daily: &["coverage_month", "relay_day"],
    monthly: &[],
    by_run: None,
    origin: Origin::Record,
};

#[derive(Clone, Debug, Default)]
pub struct EventsAsk {
    pub range: Range,
    pub groups: GroupsAsk,
    pub sort: Sort,
    /// `Day` or `Month`; `None` is `Day`.
    pub period: Option<Period>,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
}

/// The events of each period and group of kinds.
pub async fn events(
    q: &Query,
    ask: &EventsAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<StatsEventsDoc, ReadError> {
    ask.range.check()?;
    let groups = Groups::read(&ask.groups)?;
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
    groups.cite(&mut filter, ask.sort);
    if period == Period::Month {
        filter.word("period month".to_owned());
    }
    if ask.sort == Sort::Events {
        one_period(&ask.range, period)?;
    }

    let r = Reads::new(q, budget);
    let start_of = Start::Page(ask.as_of, page);
    let asked = (filter, &ask.range);
    let frame: Frame<2> = Frame::open(r, Question::Events, asked, &TABLES, start_of).await?;
    let days = ask.range.days(frame.day);
    let which = Which::Page(frame.key, frame.limit + 1);
    let of = (&*groups.of_kind(), &*groups.condition());
    let read = |which| per_group(r, (start, days), of, frame.day, (which, ask.sort));
    let mut found = read(which).await?;
    let has_next = found.len() > frame.limit;
    found.truncate(frame.limit);
    let next = found.last().filter(|_| has_next);
    let next = next.map(|e| {
        let first = match ask.sort {
            Sort::Start => e.start.into(),
            Sort::Events => e.events,
        };
        frame.next([first, e.group.into()])
    });
    let last = if frame.is_part(has_next) {
        let last = read(Which::Last).await?;
        last.first().map(|e| month_of(e.start))
    } else {
        found.last().map(|e| month_of(e.start))
    };
    let months = found.iter().map(|e| month_of(e.start)).collect();
    let coverage = of_months(r, months, last, frame.day).await?;

    let items = found.into_iter().map(|e| EventsPerPeriod {
        start: date(e.start.into()),
        group: groups.group(e.group),
        events: e.events,
        content_bytes: e.bytes,
    });
    let mut missing = Missing::default();
    missing.0.extend(coverage.missing("coverage"));
    Ok(StatsEventsDoc {
        format: StatsEventsFormat::V1,
        meaning: EventsMeaning::Sentence,
        params: EventsParams {
            by: groups.by,
            period,
        },
        items: frame.known(q, items.collect(), ("items", &groups.asked()), &mut missing),
        coverage: coverage.months,
        missing,
        complete: frame.complete(),
        citation: frame.citation(coverage.slot),
        page: StatsPage {
            next,
            plan: "stats.events".to_owned(),
        },
    })
}

/// Refuses an order by the number of events over more than one period: the largest of each would stand between those of
/// the others.
pub(super) fn one_period(range: &Range, period: Period) -> Result<(), ReadError> {
    let is_one = range.since.is_some() && range.until.is_some() && {
        let (first, last) = range.days(0);
        let (from, to) = range.months(0);
        if period == Period::Month {
            from >= to
        } else {
            first == last
        }
    };
    if is_one {
        return Ok(());
    }
    let reason = match period {
        Period::Month => "events needs one month: give month, or one month as since and until",
        _ => "events needs one day as since and until, or period=month with one month",
    };
    Err(bad("sort", reason))
}

/// The events of one group of kinds in one period.
pub(super) struct PerGroup {
    /// The first day of the period.
    pub(super) start: u16,
    /// The number of the group: `Groups::group`.
    pub(super) group: u16,
    pub(super) events: u64,
    pub(super) bytes: u64,
}

/// Which rows of an ordered answer a read gives.
#[derive(Clone, Copy)]
pub(super) enum Which<const N: usize> {
    /// At most so many after the key.
    Page(Option<[u64; N]>, usize),
    /// The first one of the last period.
    Last,
}

/// The events at the end of the insert day `cut`, in the periods whose first day `start` is one of `days`, by period and
/// group. `start` is SQL over `day`; `group`, SQL over `kind`, is the number of a group, and `of` the condition on the
/// kinds.
pub(super) async fn per_group(
    r: Reads<'_>,
    (start, (from, to)): (&str, (u16, u16)),
    (group, of): (&str, &str),
    cut: u16,
    (which, sort): (Which<2>, Sort),
) -> Result<Vec<PerGroup>, ReadError> {
    let (after, behind, order, limit) = match (which, sort) {
        (Which::Last, _) => (None, None, "start DESC, g", 1),
        (Which::Page(after, limit), Sort::Start) => {
            let after = after.map(|[start, g]| format!(" AND (start, g) > ({start}, {g})"));
            (after, None, "start, g", limit)
        }
        (Which::Page(after, limit), Sort::Events) => {
            let behind = after.map(|[events, g]| {
                format!(" AND (events < {events} OR events = {events} AND g > {g})")
            });
            (None, behind, "events DESC, g", limit)
        }
    };
    let (after, behind) = (after.unwrap_or_default(), behind.unwrap_or_default());
    let sql = format!(
        "SELECT toUInt16({start}) AS start, {group} AS g, sum(n) AS events, sum(bytes) FROM bigbrotr.kind_day FINAL \
         WHERE ins <= {cut} AND day >= toDate({from}) AND start BETWEEN {from} AND {to}{of}{after} \
         GROUP BY start, g HAVING events > 0{behind} ORDER BY {order} LIMIT {limit}"
    );
    let rows: Vec<(u16, u16, u64, u64)> = r.rows("events per period and kind", &sql, &[]).await?;
    let row = |(start, group, events, bytes)| PerGroup {
        start,
        group,
        events,
        bytes,
    };
    Ok(rows.into_iter().map(row).collect())
}

/// The last day of `kind_day`, 2106-02-07: it has every event with a later `created_at` too.
const LAST_DAY: u64 = 49_710;

/// Whole UTC days of `created_at` and their kinds.
pub(crate) struct Whole {
    kinds: Vec<u16>,
    without_restricted: bool,
    /// Days since 1970-01-01, both included; `None`: no end.
    from: u64,
    to: Option<u64>,
}

impl Whole {
    /// The days of `f`; `None` when it asks for more than whole days of kinds, or for a part of `LAST_DAY`.
    pub(crate) fn of(f: &crate::Filter) -> Option<Whole> {
        let is_of_kinds =
            f.authors.is_empty() && f.tags.is_empty() && f.relay.is_none() && f.search.is_none();
        let since = f.since.unwrap_or(0);
        let end = f.until.map(|until| until.saturating_add(1));
        let is_whole =
            since.is_multiple_of(86_400) && end.is_none_or(|end| end.is_multiple_of(86_400));
        let (from, to) = (
            since / 86_400,
            end.map(|end| (end / 86_400).saturating_sub(1)),
        );
        let is_known = from <= LAST_DAY && to.is_none_or(|to| to < LAST_DAY);
        (is_of_kinds && is_whole && is_known).then(|| Whole {
            kinds: f.kinds.clone(),
            without_restricted: f.without_restricted,
            from,
            to,
        })
    }
}

/// The events of `whole` in each group of `by`, whose key is the SQL `key` over `day` and `kind`, at most `limit` groups;
/// the last insert day of the table, and its cut. `None` when the table has no insert day yet, or when it has not the
/// date of an event that `by` asks for.
pub(crate) async fn whole_days(
    q: &Query,
    whole: &Whole,
    (key, limit): (&str, usize),
    by: Option<GroupBy>,
    budget: Budget,
) -> Result<Option<(Vec<(u64, u64)>, String, Cut)>, ReadError> {
    const TABLES: Tables = Tables {
        needed: &["kind_day"],
        daily: &[],
        monthly: &[],
        by_run: None,
        origin: Origin::Record,
    };
    let r = Reads::new(q, budget);
    let asked = (Filter::default(), &Range::default());
    let frame = Frame::<2>::open(r, Question::Events, asked, &TABLES, Start::Object(None)).await;
    let frame = match frame {
        Err(ReadError::NoStatistics { .. }) => return Ok(None),
        frame => frame?,
    };
    let to = whole.to.map(|to| format!(" AND day <= toDate({to})"));
    let without = RESTRICTED.map(|kind| kind.0.to_string()).join(", ");
    let of = match whole.without_restricted {
        true => format!(" AND kind NOT IN ({without})"),
        false => of_kinds(&whole.kinds),
    };
    let sql = format!(
        "SELECT {key} AS g, sum(n) AS events, toUInt64(max(toUInt16(day))) FROM bigbrotr.kind_day FINAL \
         WHERE ins <= {cut} AND day >= toDate({from}){to}{of} \
         GROUP BY g HAVING events > 0 ORDER BY g LIMIT {limit}",
        cut = frame.day,
        from = whole.from,
        to = to.unwrap_or_default(),
    );
    let rows: Vec<(u64, u64, u64)> = r.rows("events per group", &sql, &[]).await?;
    let is_of_days = matches!(by, Some(GroupBy::Day | GroupBy::Month));
    if is_of_days && rows.iter().any(|(_, _, day)| *day == LAST_DAY) {
        return Ok(None);
    }
    let rows = rows.into_iter().map(|(key, n, _)| (key, n)).collect();
    let complete_to = frame.complete().complete_to;
    Ok(Some((rows, complete_to, frame.into_cut())))
}

/// ` AND kind IN (1, 7)`; nothing for every kind.
pub(super) fn of_kinds(kinds: &[u16]) -> String {
    if kinds.is_empty() {
        return String::new();
    }
    let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
    format!(" AND kind IN ({})", kinds.join(", "))
}
