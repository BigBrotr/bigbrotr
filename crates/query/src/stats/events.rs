//! `stats events`: events per day or month and group of kinds, from `kind_day`.

use std::collections::{BTreeMap, BTreeSet};

use bigbrotr_core::doc::{
    Compare, Cut, EventsMeaning, EventsNumbers, EventsParams, EventsPerPeriod, EventsThen, GroupBy,
    Missing, MissingWord, Period, Question, StatsEventsDoc, StatsEventsFormat,
};
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::num::float;

use super::ask::{Filter, Paging, Range};
use super::compare::{Comparison, Key, Value, covered, ends, is_one_of};
use super::frame::{Frame, Origin, Reads, Start, Tables, bad, of_months};
use super::groups::{Groups, GroupsAsk, Sort};
use crate::cost::answered;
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
    pub compare: Option<Compare>,
    /// An insert day, days since 1970-01-01.
    pub as_of: Option<u16>,
    /// For a reader that shows no bytes on disk: they take a read of their own.
    pub without_disk: bool,
}

/// The events of each period and group of kinds.
pub async fn events(
    q: &Query,
    ask: &EventsAsk,
    page: Paging<'_>,
    budget: Budget,
) -> Result<StatsEventsDoc, ReadError> {
    answered(q, (ask, page), budget, async {
        ask.range.check()?;
        let groups = Groups::read(&ask.groups)?;
        let period = ask.period.unwrap_or(Period::Day);
        let mut filter = Filter::new(period);
        let start = match period {
            Period::Day => {
                filter.arg("period", "day");
                "day"
            }
            Period::Month => {
                filter.arg("period", "month");
                "toStartOfMonth(day)"
            }
            Period::Week => return Err(bad("period", "not day or month")),
        };
        filter.range(&ask.range);
        groups.cite(&mut filter, ask.sort);
        if period == Period::Month {
            filter.word("period month".to_owned());
        }
        filter.compare(ask.compare);
        if ask.sort == Sort::Events {
            one_period(&ask.range, period)?;
        }

        let r = Reads::new(q, budget);
        let start_of = Start::Page(ask.as_of, page);
        let frame: Frame<2> = Frame::open(r, Question::Events, filter, &TABLES, start_of).await?;
        let days = frame.days;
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
        let comparison = Comparison::of(ask.compare, period);
        let keys = others_of(comparison, &found);
        let others = others(r, &keys, start, of, frame.day).await?;
        let starts = found.iter().map(|e| e.start);
        let starts = starts.chain(keys.iter().map(|(start, _)| *start));
        let months = starts.map(month_of).collect();
        let coverage = of_months(r, months, last, frame.day).await?;

        let mut missing = Missing::default();
        let has_disk = period == Period::Month && !ask.without_disk;
        let disk = if has_disk && !found.is_empty() {
            let read = on_disk(r, &groups, found.iter().chain(&others)).await?;
            let lists = [("items", &found), ("items.compared", &others)];
            for (list, of) in lists {
                let word = match &read {
                    _ if of.is_empty() => None,
                    None => Some(MissingWord::OverBudget),
                    Some(read) if of.iter().all(|e| bytes_of(read, e).is_some()) => None,
                    Some(_) => Some(MissingWord::NotMeasured),
                };
                let word = word.map(|word| (format!("{list}.disk_bytes"), word));
                missing.0.extend(word);
            }
            Some(read)
        } else {
            None
        };
        let numbers = |e: &PerGroup| EventsNumbers {
            events: e.events,
            received_bytes: e.bytes,
            disk_bytes: disk.as_ref().map(|read| bytes_of(read.as_ref()?, e)),
        };
        let value = |e: &PerGroup| Value {
            of: float(e.events),
            as_of: frame.day,
        };
        let then = others.iter().map(|e| {
            let then = EventsThen {
                start: date(e.start.into()),
                numbers: numbers(e),
            };
            ((e.start, e.group), (value(e), then))
        });
        let then = then.collect();
        let items = found.iter().map(|e| EventsPerPeriod {
            start: date(e.start.into()),
            group: groups.group(e.group),
            numbers: numbers(e),
            against: comparison.map(|c| {
                let covered = |start| covered(&coverage.months, start);
                c.against(((e.start, e.group), value(e)), &then, covered)
            }),
        });
        missing.0.extend(coverage.missing("coverage"));
        let complete = frame.complete(&mut missing);
        let page = frame.page(next);
        Ok(StatsEventsDoc {
            format: StatsEventsFormat::V1,
            meaning: EventsMeaning::Sentence,
            params: EventsParams {
                by: groups.by,
                period,
                compare: ask.compare,
            },
            range: frame.range(),
            items: frame.known(q, items.collect(), ("items", &groups.asked()), &mut missing)?,
            skipped_kinds: q.skipped_of(&groups.kinds),
            coverage: coverage.months,
            missing,
            complete,
            citation: frame.citation(coverage.slot),
            page,
        })
    })
    .await
}

/// Whether the events of the month of `start`, its first day, have a partition of `events` of their own: from 2020 to
/// 2039. The months before have one together, and so have those after.
fn has_partition(start: u16) -> bool {
    (202_001..=203_912).contains(&month_of(start))
}

/// The bytes by month and group, `None` for the kinds that were not asked for.
type OnDisk = BTreeMap<(u16, Option<u16>), u64>;

/// The bytes of the events of `e`; `None`: no granule starts with one of its kinds, so what they take is not known, or
/// its month has no partition of its own. A month without a part, before its first event is written or after a prune,
/// takes nothing.
fn bytes_of(read: &OnDisk, e: &PerGroup) -> Option<u64> {
    let found = read.get(&(e.start, Some(e.group))).copied();
    let is_empty = || read.keys().all(|(start, _)| *start != e.start);
    let found = found.or_else(|| is_empty().then_some(0));
    found.filter(|_| has_partition(e.start))
}

/// The keys that those of `page` stand against; none without `compare`.
pub(super) fn others_of(comparison: Option<Comparison>, page: &[PerGroup]) -> Vec<Key> {
    let page = page.iter().map(|e| (e.start, e.group));
    comparison.map_or(Vec::new(), |c| c.others(page))
}

/// The events of the periods and groups `keys` that have some: `per_group`.
pub(super) async fn others(
    r: Reads<'_>,
    keys: &[Key],
    start: &str,
    of: (&str, &str),
    cut: u16,
) -> Result<Vec<PerGroup>, ReadError> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let which = (Which::Of(keys), Sort::Start);
    per_group(r, (start, ends(keys)), of, cut, which).await
}

/// The compressed bytes that the events of each (month, group) of `found` take in `events`, whatever day they came.
/// `None` when the read leaves the budget. The table is sorted by kind and has a partition for each month, so the
/// places of the marks of a part say it: a granule, 256 rows, is of the kind that it starts with. No body is read. The
/// engine refuses the marks to the user of a caller without a token; the bytes of a kind name nobody.
async fn on_disk(
    r: Reads<'_>,
    groups: &Groups,
    found: impl Iterator<Item = &PerGroup>,
) -> Result<Option<OnDisk>, ReadError> {
    let months: BTreeSet<u32> = found
        .filter(|e| has_partition(e.start))
        .map(|e| month_of(e.start))
        .collect();
    if months.is_empty() {
        return Ok(Some(BTreeMap::new()));
    }
    let months: Vec<String> = months.iter().map(|m| format!("'{m}'")).collect();
    // A wide part has a file for each column, so a granule starts at the sum of its marks. A compact one has one file
    // with the columns of a granule in a row: at its first mark they do not all start at 0, and a granule starts where
    // its first column does.
    let sql = format!(
        "SELECT toUInt16(toDate(concat(substring(part_name, 1, 4), '-', substring(part_name, 5, 2), '-01'))) AS start, \
                if(1{of}, toNullable({group}), NULL) AS g, toUInt64(ifNull(sum(next - at), 0)) \
         FROM (SELECT part_name, kind, at, leadInFrame(at, 1, at) OVER \
                 (PARTITION BY part_name ORDER BY mark_number ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) AS next \
               FROM (SELECT part_name, mark_number, kind, \
                       if(max(mark_number = 0 AND arrayMax(marks) > 0) OVER (PARTITION BY part_name), \
                          `kind.mark`.1, arraySum(marks)) AS at \
                     FROM (SELECT part_name, mark_number, kind, `kind.mark`, \
                             arrayMap(m -> ifNull(m.1, 0), [COLUMNS('[.]mark$')]) AS marks \
                           FROM mergeTreeIndex({database}, events, with_marks = true) \
                           WHERE substring(part_name, 1, 6) IN ({months})))) \
         GROUP BY start, g",
        group = groups.of_kind(),
        database = r.database(),
        months = months.join(", "),
        of = groups.condition(),
    );
    match r
        .whole()
        .rows::<(u16, Option<u16>, u64)>("bytes on disk by kind", &sql, &[])
        .await
    {
        Ok(rows) => Ok(Some(
            rows.into_iter()
                .map(|(start, g, n)| ((start, g), n))
                .collect(),
        )),
        Err(ReadError::QueryTooBroad { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Refuses an order by the number of events over more than one period: the largest of each would stand between those of
/// the others.
pub(super) fn one_period(range: &Range, period: Period) -> Result<(), ReadError> {
    let is_one = range.since.is_named() && range.until.is_some() && {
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
pub(super) enum Which<'k, const N: usize> {
    /// At most so many after the key.
    Page(Option<[u64; N]>, usize),
    /// The first one of the last period.
    Last,
    /// Those with one of these keys, at least one.
    Of(&'k [Key]),
}

/// The events at the end of the insert day `cut`, in the periods whose first day `start` is one of `days`, by period and
/// group. `start` is SQL over `day`; `group`, SQL over `kind`, is the number of a group, and `of` the condition on the
/// kinds.
pub(super) async fn per_group(
    r: Reads<'_>,
    (start, (from, to)): (&str, (u16, u16)),
    (group, of): (&str, &str),
    cut: u16,
    (which, sort): (Which<'_, 2>, Sort),
) -> Result<Vec<PerGroup>, ReadError> {
    let (after, behind, order, limit) = match (which, sort) {
        (Which::Last, _) => (None, None, "start DESC, g", 1),
        (Which::Of(keys), _) => {
            let is_asked = is_one_of("(start, g)", keys, |start| start);
            (Some(is_asked), None, "start, g", keys.len())
        }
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

    /// The condition on `kind`, from its `AND` on.
    fn of_kinds(&self) -> String {
        let without = RESTRICTED.map(|kind| kind.0.to_string()).join(", ");
        match self.without_restricted {
            true => format!(" AND kind NOT IN ({without})"),
            false => of_kinds(&self.kinds),
        }
    }

    /// The same days and kinds, as a condition on the `created_at` and the `kind` of an event.
    pub(crate) fn of_event(&self) -> String {
        let to = self.to.map(|to| (to + 1) * 86_400);
        let to = to.map_or(String::new(), |to| format!(" AND created_at < {to}"));
        format!(
            "created_at >= {}{to}{}",
            self.from * 86_400,
            self.of_kinds()
        )
    }
}

/// The events of whole days, as `kind_day` has them.
pub(crate) struct OfDays {
    /// The key of each group, and its events.
    pub(crate) rows: Vec<(u64, u64)>,
    /// The last insert day of the table, as a number and as a date, and its cut.
    pub(crate) day: u16,
    pub(crate) complete_to: String,
    pub(crate) cut: Cut,
}

/// The events of `whole` in each group of `by`, whose key is the SQL `key` over `day` and `kind`, at most `limit` groups.
/// `None` when the table has no insert day yet, or when it has not the date of an event that `by` asks for.
pub(crate) async fn whole_days(
    q: &Query,
    whole: &Whole,
    (key, limit): (&str, usize),
    by: Option<GroupBy>,
    budget: Budget,
) -> Result<Option<OfDays>, ReadError> {
    const TABLES: Tables = Tables {
        needed: &["kind_day"],
        daily: &[],
        monthly: &[],
        by_run: None,
        origin: Origin::Record,
    };
    let r = Reads::new(q, budget);
    let asked = Filter::new(Period::Day);
    let frame = Frame::<2>::open(r, Question::Events, asked, &TABLES, Start::Object(None)).await;
    let frame = match frame {
        Err(ReadError::NoStatistics(_)) => return Ok(None),
        frame => frame?,
    };
    let to = whole.to.map(|to| format!(" AND day <= toDate({to})"));
    let of = whole.of_kinds();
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
    Ok(Some(OfDays {
        rows: rows.into_iter().map(|(key, n, _)| (key, n)).collect(),
        day: frame.day,
        complete_to: frame.complete_to(),
        cut: frame.into_cut(),
    }))
}

/// ` AND kind IN (1, 7)`; nothing for every kind.
pub(super) fn of_kinds(kinds: &[u16]) -> String {
    if kinds.is_empty() {
        return String::new();
    }
    let kinds: Vec<String> = kinds.iter().map(u16::to_string).collect();
    format!(" AND kind IN ({})", kinds.join(", "))
}
