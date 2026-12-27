//! The chart of a question over time (docs/spec/web.md#stats-page): a column for each day, week or month up to the end of its
//! numbers, also for one that has none, and no more of them than a page has room for.

use bigbrotr_core::doc::Period;

use super::own::{self, Own, week_of};
use crate::web::address::Address;
use crate::web::chart::{self, Axis, Chart, Frame, Plot, Series, Value};
use crate::web::fmt;

/// The periods of a chart at most, by day and by month. An author can write any date, so two events can be a century
/// apart, and a period with no event takes a place too. The days are a year and the month before it, each with up to
/// `DAY_BYTES` of the page (docs/spec/web.md#speed).
pub(super) const MOST_DAYS: u16 = 400;
const DAY_BYTES: usize = 155;
const MOST_MONTHS: i64 = 120;
/// A chart with more periods has one form, and so has one beside a long filter: the page has no bytes for two
/// (docs/spec/web.md#speed).
const TWO_FORMS: usize = 60;

/// The parameters over so many bytes are long: a filter of hundreds of kinds. Then no link of the row over the chart has
/// them, and "Cite, download, query" has them for the document of the chart alone.
const LONG: usize = 600;
/// The bytes that the page of a long request takes for each one of its parameters, which it writes nine times at most,
/// some with a space after each comma, and the bytes that it has for them beside `MOST_DAYS`: the rest is taken from the days.
const COPIES: usize = 12;
const FREE: usize = 11_000;

pub(super) fn is_long(own: &Address) -> bool {
    own.bytes() > LONG
}

/// The days of the chart that a page with the parameters `own` has room for.
pub(super) fn most_days(own: &Address) -> u16 {
    if !is_long(own) {
        return MOST_DAYS;
    }
    let over = (own.bytes() * COPIES).saturating_sub(FREE) / DAY_BYTES;
    let days = u16::try_from(over).map_or(0, |over| MOST_DAYS.saturating_sub(over));
    // a month at least
    days.max(31)
}

/// One thing that a chart follows over time.
#[derive(Default)]
pub(super) struct Line {
    /// Told from the others by it; empty for one alone.
    pub name: String,
    /// The periods that have a value, by their first day, the oldest first.
    pub values: Vec<(i64, Value)>,
    /// What the numbers say of a period beside its value, a cell for each of the heads.
    pub beside: Vec<(i64, Vec<String>)>,
}

/// The numbers of a question by day, week or month.
pub(super) struct OverTime {
    pub period: Period,
    /// What the chart shows, "Events seen", before "by day" or "by month".
    pub what: &'static str,
    /// What is counted, "events".
    pub unit: &'static str,
    /// The first and the last day of the request, days since 1970-01-01.
    pub span: (i64, i64),
    /// The periods that there is room for: fewer than `MOST_DAYS` where a long filter takes it.
    pub most_days: u16,
    /// One: columns. More of one whole: a line for each on one scale. More of their own: a small chart for each.
    pub lines: Vec<Line>,
    pub is_one_whole: bool,
    /// The heads of what stands beside each value.
    pub heads: Vec<String>,
    /// The words of a period that has none.
    pub none: &'static str,
}

/// The periods with a value that have no room on the chart.
pub(super) struct Earlier {
    /// `400 days`
    pub most: String,
    /// The first one, in words.
    pub first: String,
    /// The last one, as `until` takes it.
    until: String,
}

impl Earlier {
    /// The same question up to the last period that has no room.
    pub(super) fn to(&self, own: &Own) -> String {
        own.to(&["cursor"], &[("until", &self.until)])
    }
}

impl OverTime {
    /// The place of the period of `day` among all the periods since the year 0.
    fn place(&self, day: i64) -> i64 {
        match (self.period, fmt::civil(day)) {
            (Period::Month, (year, month, _)) => year * 12 + month - 1,
            (Period::Week, _) => week_of(day).div_euclid(7),
            (Period::Day, _) => day,
        }
    }

    /// The chart, and what is left out of it. `cut`: the last day of the numbers. Up to it a period with no value had
    /// none, which is known; after it a period is there only with a value. `goes_on`: the document has a next page, so
    /// nothing is known of the periods after its last one.
    pub(super) fn draw(mut self, cut: i64, goes_on: bool) -> (Chart, Option<Earlier>) {
        let (from, to) = self.span;
        let last = self.lines.iter().filter_map(|line| line.values.last());
        let last = last.map(|(start, _)| *start).max();
        let end = match last {
            Some(last) if goes_on => last,
            Some(last) => to.min(cut).max(last),
            None => to.min(cut),
        };
        let end = self.place(end);
        let most = i64::from(self.most_days);
        let most = match self.period {
            Period::Month => MOST_MONTHS.min(most),
            Period::Day | Period::Week => most,
        };
        let least = end + 1 - most;
        let mut lines = std::mem::take(&mut self.lines);
        let mut early: Vec<i64> = Vec::new();
        for line in &mut lines {
            let of = line
                .values
                .partition_point(|(start, _)| self.place(*start) < least);
            early.extend(line.values.drain(..of).map(|(start, _)| start));
        }
        let first = lines.iter().filter_map(|line| line.values.first());
        let first = first.map(|(start, _)| *start).min().unwrap_or(from);
        let first = self.place(first).max(least);

        let places = first..=end;
        let n = places.clone().count();
        let series: Vec<Series<'_>> = lines
            .iter()
            .map(|line| {
                let mut rest = line.values.iter().peekable();
                let values = places.clone().map(|place| {
                    let own = rest.next_if(|(start, _)| self.place(*start) == place);
                    own.map_or(Value::None(self.none), |(_, value)| value.clone())
                });
                Series {
                    name: &line.name,
                    values: values.collect(),
                }
            })
            .collect();
        let (x, period, by) = match self.period {
            Period::Month => {
                let (year, month) = (first.div_euclid(12), first.rem_euclid(12) + 1);
                (Axis::Months { year, month }, "Month", "month")
            }
            // the place of a week is that of its Monday
            Period::Week => (
                Axis::Weeks {
                    first: first * 7 + 4,
                },
                "Week",
                "week",
            ),
            Period::Day => (Axis::Days { first }, "Day", "day"),
        };
        let plot = Plot {
            x,
            period,
            unit: self.unit,
        };
        let frame = Frame {
            id: "over-time",
            what: &format!("{} by {by}", self.what),
            is_narrow: n > TWO_FORMS || self.most_days < MOST_DAYS,
        };
        let mut chart = match series.as_slice() {
            [one] => chart::columns(&frame, &plot, &one.values),
            many if self.is_one_whole => chart::series(&frame, &plot, many),
            many => chart::multiples(&frame, &plot, many),
        };
        if !self.heads.is_empty() && n > 0 {
            let cells: Vec<Vec<Vec<String>>> = lines
                .iter()
                .map(|line| {
                    let mut rest = line.beside.iter().peekable();
                    while rest
                        .next_if(|(start, _)| self.place(*start) < first)
                        .is_some()
                    {}
                    let cells = places.clone().map(|place| {
                        let own = rest.next_if(|(start, _)| self.place(*start) == place);
                        own.map(|(_, cells)| cells.clone()).unwrap_or_default()
                    });
                    cells.collect()
                })
                .collect();
            chart.numbers = chart::numbers_beside(&frame, &plot, &series, (&self.heads, &cells));
        }
        (chart, self.earlier(&early, most))
    }

    /// Of the periods `early`, which have no room.
    fn earlier(&self, early: &[i64], most: i64) -> Option<Earlier> {
        let (first, last) = (*early.iter().min()?, *early.iter().max()?);
        let last = fmt::day(last);
        let (year, month, _) = fmt::civil(first);
        Some(match self.period {
            Period::Month => Earlier {
                most: format!("{most} months"),
                first: fmt::month_said(year, month),
                until: last.get(..7).unwrap_or(&last).to_owned(),
            },
            Period::Week | Period::Day => Earlier {
                most: format!("{most} {}s", own::word(self.period)),
                first: fmt::day_said(first),
                until: last,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::params::Page;

    /// 2026-12-09.
    const CUT: i64 = 20_796;

    fn over_time(is_by_month: bool, span: (i64, i64), starts: &[i64]) -> OverTime {
        OverTime {
            period: if is_by_month {
                Period::Month
            } else {
                Period::Day
            },
            what: "Events seen",
            unit: "events",
            span,
            most_days: MOST_DAYS,
            lines: vec![Line {
                name: String::new(),
                values: starts.iter().map(|at| (*at, Value::Whole(7.0))).collect(),
                beside: Vec::new(),
            }],
            is_one_whole: false,
            heads: Vec::new(),
            none: "no event seen",
        }
    }

    /// The first cells of the table of the chart: the periods.
    fn periods(chart: &Chart) -> Vec<String> {
        let rows = chart.numbers.as_str().split("<tbody>").nth(1);
        let rows = rows.into_iter().flat_map(|rows| rows.split("<tr").skip(1));
        let first = rows.filter_map(|row| row.split("<td>").nth(1)?.split('<').next());
        first.map(str::to_owned).collect()
    }

    // Property: a chart goes up to the last day of the numbers, or of the request before it, and to the last period with a
    // value where a next page follows; a period with no value has its place. Source of truth: docs/spec/web.md#stats-page;
    // the days by hand (20,796 is 2026-12-09).
    #[test]
    fn a_chart_ends_where_its_numbers_do() {
        let ends = |of: OverTime, goes_on| {
            let (chart, earlier) = of.draw(CUT, goes_on);
            assert!(earlier.is_none());
            let of = periods(&chart);
            (of.len(), of.last().cloned().unwrap_or_default())
        };
        let last = |n: usize, day: &str| (n, day.to_owned());
        let span = (CUT - 29, CUT + 5);
        assert_eq!(
            ends(over_time(false, span, &[CUT - 9, CUT - 5]), false),
            last(10, "2026-12-09")
        );
        assert_eq!(
            ends(over_time(false, span, &[CUT - 9, CUT - 5]), true),
            last(5, "2026-12-04")
        );
        assert_eq!(
            ends(over_time(false, span, &[]), false),
            last(30, "2026-12-09")
        );
        assert_eq!(
            ends(over_time(false, (CUT - 9, CUT - 2), &[]), false),
            last(8, "2026-12-07")
        );
        // a date after the numbers is there when the document has it
        assert_eq!(
            ends(over_time(false, span, &[CUT, CUT + 3]), false),
            last(4, "2026-12-12")
        );
        // from September to December, with no event in the last two months
        assert_eq!(
            ends(over_time(true, (20_697, 20_818), &[20_697]), false),
            last(4, "2026-12")
        );
        assert_eq!(
            ends(over_time(false, (CUT + 9, CUT + 20), &[]), false),
            last(0, "")
        );
    }

    // Property: a chart has 400 days or 120 months, the last ones, and names the first period and the last one that it has
    // no room for. Source of truth: docs/spec/web.md#stats-page, "400 days or 120 months at most".
    #[test]
    fn a_chart_has_room_for_so_many() {
        let own = Own {
            path: "/stats/events",
            address: Address(vec![("since".to_owned(), "1970-01".to_owned())]),
            today: CUT + 1,
            page: Page::default(),
        };
        let room = CUT + 1 - i64::from(MOST_DAYS);
        let (chart, earlier) =
            over_time(false, (0, CUT), &[0, 900, room - 1, room, CUT]).draw(CUT, false);
        assert_eq!(periods(&chart).len(), 400);
        let earlier = earlier.unwrap();
        assert_eq!(
            (&*earlier.most, &*earlier.first),
            ("400 days", "1 January 1970")
        );
        let until = fmt::day(room - 1);
        assert_eq!(
            earlier.to(&own),
            format!("/stats/events?since=1970-01&until={until}")
        );
        let (_, none) = over_time(false, (0, CUT), &[room, CUT]).draw(CUT, false);
        assert!(none.is_none());

        // 2026-12 and the 119 months before it: from 2017-01 on, day 17,167
        let (chart, earlier) =
            over_time(true, (0, CUT), &[31, 17_136, 17_167, 20_758]).draw(CUT, false);
        let months = periods(&chart);
        assert_eq!(
            (months.len(), &*months[0], &*months[119]),
            (120, "2017-01", "2026-12")
        );
        let earlier = earlier.unwrap();
        assert_eq!(
            (&*earlier.most, &*earlier.first),
            ("120 months", "February 1970")
        );
        assert!(earlier.to(&own).ends_with("until=2016-12"));
    }
}
