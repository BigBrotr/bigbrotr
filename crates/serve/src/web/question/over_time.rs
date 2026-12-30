//! The chart of a question over time (docs/spec/web.md#stats-page): a column for each day, week or month up to the end of its
//! numbers, also for one that has none, and no more of them than a page has room for.

use std::collections::BTreeMap;

use bigbrotr_core::doc::Period;

use askama::Template;

use super::own::{self, Own, week_of};
use super::periods::Periods;
use crate::web::address::Address;
use crate::web::blocks::Source;
use crate::web::chart::{self, Axis, Chart, Frame, Plot, Series, Then, Value};
use crate::web::fmt;
use crate::web::html::Html;

/// The periods of a chart at most, by day and by month. An author can write any date, so two events can be a century
/// apart, and a period with no event takes a place too. The days are a year and the month before it, each with up to
/// `DAY_BYTES` of the page (docs/spec/web.md#speed).
pub(super) const MOST_DAYS: u16 = 400;
const DAY_BYTES: usize = 155;
pub(super) const MOST_MONTHS: u16 = 120;
/// A chart with more periods has one form, and so has one beside a long filter: the page has no bytes for two
/// (docs/spec/web.md#speed).
pub(in crate::web) const TWO_FORMS: usize = 60;

/// The numbers are those of the newest periods where the chart has more than a month of days: a reader looks at the last
/// ones, and a cell takes 30 bytes, with up to 36 in a row.
const MANY_ROWS: usize = 31;
pub(in crate::web) const NEWEST: usize = 24;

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
    /// What is counted, where it is one kind.
    pub kind: Option<u16>,
    /// The periods that have a value, by their first day, the oldest first.
    pub values: Vec<(i64, Value)>,
    /// What the numbers say of a period beside its value, a cell for each of the heads.
    pub beside: Vec<(i64, Vec<String>)>,
    /// The numbers of the other period that the values stand against, where the request compares.
    pub then: Vec<(i64, f64)>,
}

/// The numbers of a question by day, week or month.
pub(super) struct OverTime<'a> {
    pub periods: Periods<'a>,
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
    /// The name of the other period, where each value stands against one.
    pub against: Option<&'static str>,
    /// The heads of what stands beside each value.
    pub heads: Vec<String>,
}

/// Under a table that has the newest of its periods alone.
#[derive(Template)]
#[template(
    source = r#"<p class="denom">The newest <span class="d">{{ newest }}</span> of the <span class="d">{{ all }}</span> {{ periods }}{{ of }}: {% if let Some(csv) = csv %}<a href="{{ csv }}">the CSV has them all</a>{% else %}the CSV has them all{% endif %}.</p>"#,
    ext = "html"
)]
struct Newest<'a> {
    newest: usize,
    all: usize,
    periods: &'a str,
    of: &'a str,
    csv: Option<&'a str>,
}

/// `table` with the `shown` newest of the `all` periods, and under it where the others are: in the file `csv`.
pub(super) fn newest(
    table: Html,
    (shown, all, periods, of): (usize, usize, &str, &str),
    csv: Option<&str>,
) -> Html {
    let under = Html::of(&Newest {
        newest: shown,
        all,
        periods,
        of,
        csv,
    });
    Html::of(&super::Lines {
        lines: vec![table, under],
    })
}

/// The file of the document of a page. The address of a long request stands under "Cite, download, query" alone.
pub(super) fn csv_of(sources: &[Source]) -> Option<&str> {
    let csv = sources.first()?.csv.as_deref();
    csv.filter(|csv| csv.len() <= LONG)
}

/// The periods that have no room on the page.
#[derive(Clone)]
pub(super) struct Earlier {
    /// `400 days`
    pub most: String,
    /// The first one with a value, in words, where the document has it.
    pub first: Option<String>,
    /// The last one, as `until` takes it.
    pub until: String,
    /// Where the document of the page begins after them, as `since` takes it; none where it has them too.
    pub from: Option<String>,
}

impl Earlier {
    /// The same question up to the last period that has no room.
    pub(super) fn to(&self, own: &Own) -> String {
        own.to(&["cursor"], &[("until", &self.until)])
    }
}

impl OverTime<'_> {
    /// The place of the period of `day` among all the periods since the year 0.
    fn place(&self, day: i64) -> i64 {
        match (self.periods.period, fmt::civil(day)) {
            (Period::Month, (year, month, _)) => year * 12 + month - 1,
            (Period::Week, _) => week_of(day).div_euclid(7),
            (Period::Day, _) => day,
        }
    }

    /// The first day of the period at `place`.
    fn day(&self, place: i64) -> i64 {
        match self.periods.period {
            Period::Month => fmt::first_day(place.div_euclid(12), place.rem_euclid(12) + 1),
            // the place of a week is that of its Monday
            Period::Week => place * 7 + 4,
            Period::Day => place,
        }
    }

    /// The x axis from the period at `first` on, with the word of its periods.
    fn plot(&self, first: i64) -> Plot<'static> {
        let (x, period) = match self.periods.period {
            Period::Month => {
                let (year, month) = (first.div_euclid(12), first.rem_euclid(12) + 1);
                (Axis::Months { year, month }, "Month")
            }
            Period::Week => {
                let first = self.day(first);
                (Axis::Weeks { first }, "Week")
            }
            Period::Day => (Axis::Days { first }, "Day"),
        };
        Plot {
            x,
            period,
            unit: self.unit,
        }
    }

    /// The chart, and what is before it. `cut`: the last day of the numbers. Up to it a period with no value had
    /// none, which is known; after it a period is there only with a value. `goes_on`: the document has a next page, so
    /// nothing is known of the periods after its last one. `csv`: the file of the document.
    pub(super) fn draw(
        self,
        cut: i64,
        goes_on: bool,
        csv: Option<&str>,
    ) -> (Chart, Option<Earlier>, Option<String>) {
        self.draw_as("over-time", cut, goes_on, csv)
    }

    /// The same with an `id` of its own, for a page with more than one.
    pub(super) fn draw_as(
        mut self,
        id: &str,
        cut: i64,
        goes_on: bool,
        csv: Option<&str>,
    ) -> (Chart, Option<Earlier>, Option<String>) {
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
        let most = match self.periods.period {
            Period::Month => i64::from(MOST_MONTHS).min(most),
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
        let earlier = self.earlier(&early, most);
        let nothing_before = match earlier {
            Some(_) => None,
            None => self.nothing_before(&lines, first),
        };

        let n = (first..=end).count();
        // the values of a line from the period at `first` on
        let values = |line: &Line, first: i64| -> Vec<Value> {
            let mut rest = line.values.iter().peekable();
            while rest
                .next_if(|(start, _)| self.place(*start) < first)
                .is_some()
            {}
            let of = |place: i64| {
                let own = rest.next_if(|(start, _)| self.place(*start) == place);
                own.map_or_else(
                    || Value::None(self.periods.none(line.kind, self.day(place))),
                    |(_, value)| value.clone(),
                )
            };
            (first..=end).map(of).collect()
        };
        let all = |first: i64| -> Vec<Series<'_>> {
            let of = lines.iter().map(|line| Series {
                name: &line.name,
                values: values(line, first),
            });
            of.collect()
        };
        let plot = self.plot(first);
        let frame = Frame {
            id,
            what: &format!("{} by {}", self.what, own::word(self.periods.period)),
            is_narrow: n > TWO_FORMS || self.most_days < MOST_DAYS,
        };
        let series = all(first);
        let is_apart = series.len() > 1 && !self.is_one_whole;
        let then = |line: &Line| -> Vec<Option<f64>> {
            let of = |(start, then): &(i64, f64)| (self.place(*start), *then);
            let of: BTreeMap<i64, f64> = line.then.iter().map(of).collect();
            (first..=end).map(|place| of.get(&place).copied()).collect()
        };
        let then = self.against.map(|name| Then {
            name,
            values: lines.iter().map(then).collect(),
        });
        let mut chart = match series.as_slice() {
            [one] => chart::columns_against(&frame, &plot, &one.values, then.as_ref()),
            many if self.is_one_whole => chart::series(&frame, &plot, many),
            many => chart::multiples_against(&frame, &plot, many, then.as_ref()),
        };
        if n > 0 && (is_apart || !self.heads.is_empty() || n > MANY_ROWS) {
            let is_cut = n > MANY_ROWS;
            let newest_ones = (first..=end).rev().nth(NEWEST - 1);
            let from = newest_ones.filter(|_| is_cut).unwrap_or(first);
            let cells: Vec<Vec<Vec<String>>> = lines
                .iter()
                .map(|line| self.beside(line, from..=end))
                .collect();
            let series = if is_cut { all(from) } else { series };
            chart.numbers =
                chart::numbers_beside(&frame, &self.plot(from), &series, (&self.heads, &cells));
            if is_cut {
                let periods = format!("{}s", own::word(self.periods.period));
                chart.numbers = newest(chart.numbers, (NEWEST, n, &periods, " of the chart"), csv);
            }
        }
        (chart, earlier, nothing_before)
    }

    /// What stands beside the values of `line` in the periods at `places`.
    fn beside(&self, line: &Line, places: std::ops::RangeInclusive<i64>) -> Vec<Vec<String>> {
        let mut rest = line.beside.iter().peekable();
        while rest
            .next_if(|(start, _)| self.place(*start) < *places.start())
            .is_some()
        {}
        let cells = places.map(|place| {
            let own = rest.next_if(|(start, _)| self.place(*start) == place);
            own.map(|(_, cells)| cells.clone()).unwrap_or_default()
        });
        cells.collect()
    }

    /// "Nothing before 28 November 2026: no event seen.", where the request begins before the period at `first`, which has the
    /// first value of `lines`. A request of all time begins nowhere.
    fn nothing_before(&self, lines: &[Line], first: i64) -> Option<String> {
        let (from, _) = self.span;
        let of = lines.iter().find(|line| !line.values.is_empty())?;
        (from > 0 && self.place(from) < first).then(|| {
            let start = self.day(first);
            let (year, month, _) = fmt::civil(start);
            let named = match self.periods.period {
                Period::Month => fmt::month_said(year, month),
                Period::Week => format!("the week of {}", fmt::day_said(start)),
                Period::Day => fmt::day_said(start),
            };
            let why = self.periods.none(of.kind, self.day(first - 1));
            format!("Nothing before {named}: {why}.")
        })
    }

    /// Of the periods `early`, which have no room.
    fn earlier(&self, early: &[i64], most: i64) -> Option<Earlier> {
        let (first, last) = (*early.iter().min()?, *early.iter().max()?);
        let last = fmt::day(last);
        let (year, month, _) = fmt::civil(first);
        Some(match self.periods.period {
            Period::Month => Earlier {
                most: format!("{most} months"),
                first: Some(fmt::month_said(year, month)),
                until: last.get(..7).unwrap_or(&last).to_owned(),
                from: None,
            },
            Period::Week | Period::Day => Earlier {
                most: format!("{most} {}s", own::word(self.periods.period)),
                first: Some(fmt::day_said(first)),
                until: last,
                from: None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::params::Page;
    use crate::web::html;

    /// 2026-12-09.
    const CUT: i64 = 20_796;

    fn over_time(is_by_month: bool, span: (i64, i64), starts: &[i64]) -> OverTime<'static> {
        OverTime {
            periods: Periods {
                period: if is_by_month {
                    Period::Month
                } else {
                    Period::Day
                },
                as_of: "2026-12-09",
                coverage: None,
                failed: &[],
                is_after_end: false,
                skipped: &[],
                left_out: &[],
                none: "no event seen",
            },
            what: "Events seen",
            unit: "events",
            span,
            most_days: MOST_DAYS,
            lines: vec![Line {
                name: String::new(),
                kind: None,
                values: starts.iter().map(|at| (*at, Value::Whole(7.0))).collect(),
                beside: Vec::new(),
                then: Vec::new(),
            }],
            is_one_whole: false,
            against: None,
            heads: Vec::new(),
        }
    }

    /// The periods of the table of the chart, by the first cell of each row: one, or "2026-12-05 to 2026-12-09".
    fn periods(chart: &Chart) -> Vec<String> {
        let rows = chart.numbers.as_str().split("<tbody>").nth(1);
        let rows = rows.into_iter().flat_map(|rows| rows.split("<tr").skip(1));
        let first = rows.filter_map(|row| row.split("<td>").nth(1)?.split('<').next());
        let each = |row: &str| -> Vec<String> {
            let (from, to) = row.split_once(" to ").unwrap_or((row, row));
            let days = fmt::first_of(from).unwrap()..=fmt::first_of(to).unwrap();
            let mut all: Vec<String> = days
                .map(|day| fmt::day(day)[..from.len()].to_owned())
                .collect();
            all.dedup();
            all
        };
        first.flat_map(each).collect()
    }

    // Property: a chart goes up to the last day of the numbers, or of the request before it, and to the last period with a
    // value where a next page follows; a period with no value has its place. Source of truth: docs/spec/web.md#stats-page;
    // the days by hand (20,796 is 2026-12-09).
    #[test]
    fn a_chart_ends_where_its_numbers_do() {
        let ends = |of: OverTime<'_>, goes_on| {
            let (chart, earlier, _) = of.draw(CUT, goes_on, None);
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

    // Property: a request that begins before the first value says so, with the word of the periods before it, and one of all
    // time, or one that the first value begins, says nothing. Source of truth: docs/spec/web.md#stats-page; the days by hand.
    #[test]
    fn a_chart_says_where_its_numbers_begin() {
        let says = |of: OverTime<'_>| of.draw(CUT, false, None).2.unwrap_or_default();
        let from = |from: i64| over_time(false, (from, CUT), &[CUT - 11, CUT]);
        assert_eq!(
            says(from(CUT - 29)),
            "Nothing before 28 November 2026: no event seen."
        );
        assert_eq!((says(from(CUT - 11)), says(from(0))), Default::default());
        assert_eq!(
            says(over_time(true, (20_454, CUT), &[20_758])),
            "Nothing before November 2026: no event seen."
        );
        assert_eq!(says(over_time(false, (CUT - 29, CUT), &[])), "");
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
        let (chart, earlier, nothing) =
            over_time(false, (0, CUT), &[0, 900, room - 1, room, CUT]).draw(CUT, false, None);
        let shown = |chart: &Chart| {
            let months = periods(chart);
            let ends = [months.first(), months.last()].map(|at| at.cloned().unwrap_or_default());
            (months.len(), ends, html::read(chart.numbers.as_str()))
        };
        // the chart has all of them, and its numbers the newest ones
        let (n, ends, said) = shown(&chart);
        assert_eq!(
            (n, ends),
            (24, ["2026-11-16", "2026-12-09"].map(str::to_owned))
        );
        assert!(
            said.contains("The newest 24 of the 400 days of the chart"),
            "{said}"
        );
        assert_eq!(nothing, None);
        let earlier = earlier.unwrap();
        assert_eq!(
            (&*earlier.most, earlier.first.as_deref().unwrap()),
            ("400 days", "1 January 1970")
        );
        let until = fmt::day(room - 1);
        assert_eq!(
            earlier.to(&own),
            format!("/stats/events?since=1970-01&until={until}")
        );
        let (_, none, _) = over_time(false, (0, CUT), &[room, CUT]).draw(CUT, false, None);
        assert!(none.is_none());

        // 2026-12 and the 119 months before it: from 2017-01 on, day 17,167
        let (chart, earlier, _) =
            over_time(true, (0, CUT), &[31, 17_136, 17_167, 20_758]).draw(CUT, false, None);
        let (n, ends, said) = shown(&chart);
        assert_eq!((n, ends), (24, ["2025-01", "2026-12"].map(str::to_owned)));
        assert!(
            said.contains("The newest 24 of the 120 months of the chart"),
            "{said}"
        );
        let earlier = earlier.unwrap();
        assert_eq!(
            (&*earlier.most, earlier.first.as_deref().unwrap()),
            ("120 months", "February 1970")
        );
        assert!(earlier.to(&own).ends_with("until=2016-12"));
    }
}
