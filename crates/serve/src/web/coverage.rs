//! The coverage of the history (docs/spec/web.md#coverage): what part of the past each collected relay was asked for, and
//! with which result. The parameters are those of `/v1/coverage`: without `by` the page has its two lists, and with it
//! the one that it names.

use askama::Template;
use axum::extract::RawQuery;
use bigbrotr_core::doc::{
    CollectionRole, CoverageDoc, CoverageItems, HistoryReach, MethodCoverage, MonthRelays,
    ReadingOutcome, RelayCoverage, Window,
};
use bigbrotr_core::time::created_day;
use bigbrotr_core::{Method, num};
use bigbrotr_query::{By, CoverageFilter};

use super::address::Address;
use super::blocks::{Answer, Source, Title, or_unread};
use super::chart::{
    self, Axis as Along, Band, Chart, Frame, Part, Period, Plot, Series, Share as Of, Tables,
    Value as Drawn,
};
use super::counted::{last_month, month_said};
use super::filters::Filters;
use super::fmt;
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::relay;
use super::relay_cells as cells;
use super::state;
use crate::http::Problem;
use crate::http::api::coverage::filter;
use crate::http::params::{self, Params};

pub(super) const PATH: &str = Place::Coverage.path();
const JSON: &str = "/v1/coverage";

/// The months beside the relays; `by=month` has pages of them.
const MONTHS: u16 = 12;
/// The stopped windows in the row of a relay; the document has them all.
const STOPPED: usize = 3;
/// The oldest start of the axis that no filter asks for, 2020-01-01: no event was signed before that year, but an author
/// can write any date.
const OLDEST: u64 = 1_577_836_800;
/// The relays of a page at most: each has a drawing, and the page keeps its bytes (docs/spec/web.md#speed).
const RELAYS: u16 = 20;
const DAY: u64 = 86_400;
/// The shortest month, in seconds.
const MONTH: u64 = 28 * DAY;
/// The bytes of the rows of the relays: what the page writes beside them leaves so much of its budget
/// (docs/spec/web.md#speed). A row takes `ROW` of them and its texts, and the bands share the rest.
const ROOM: usize = 46_000;
const ROW: usize = 200;

/// The filters of the relays: each value is a link. The first list of names takes several values.
const SEVERAL: [(&str, &[&str]); 2] = [
    ("network", &["clearnet", "tor", "i2p", "loki"]),
    ("state", &["active", "dormant", "blocked"]),
];
const METHODS: [Method; 2] = [Method::Req, Method::Neg];

pub(super) async fn coverage(
    visit: Visit,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Html, Problem> {
    p.one("tables", params::word::<String>);
    let by = p.one("by", params::word::<By>);
    let filter = filter(&mut p);
    let asked = p.page();
    p.done()?;
    let address = Address(params::pairs(query.as_deref().unwrap_or_default())?);
    let of_page = if address.has("limit") {
        asked.limit.min(RELAYS)
    } else {
        RELAYS
    };
    // The cursor of a page with two lists is that of the relays, as the document has it.
    let by = by.or_else(|| asked.after().map(|_| By::Relay));
    let (q, budget) = (visit.query(), visit.budget());
    let months = async {
        let times = CoverageFilter {
            since: filter.since,
            until: filter.until,
            ..CoverageFilter::default()
        };
        let list = match by {
            Some(By::Relay) => return Ok(None),
            Some(By::Month) => q.coverage(By::Month, &filter, asked.limit, asked.after(), budget),
            None => q.coverage(By::Month, &times, MONTHS, None, budget),
        };
        list.await.map(Some)
    };
    let relays = async {
        if by == Some(By::Month) {
            return Ok(None);
        }
        let list = q.coverage(By::Relay, &filter, of_page, asked.after(), budget);
        list.await.map(Some)
    };
    let (months, relays) = visit.both(months, relays).await;
    // Two lists beside each other: the one whose read failed has its notice while the other one is there.
    let (months, relays, failed) = match (months, relays) {
        (Ok(Some(months)), relays) => match or_unread("The windows of each relay", relays)? {
            Ok(relays) => (Some(months), relays, None),
            Err(unread) => (Some(months), None, Some(unread.notice)),
        },
        (months, Ok(Some(relays))) => match or_unread("The months", months)? {
            Ok(months) => (months, Some(relays), None),
            Err(unread) => (None, Some(relays), Some(unread.notice)),
        },
        (months, relays) => (months?, relays?, None),
    };
    let has_rows = |doc: &CoverageDoc| match &doc.items {
        CoverageItems::Relays(relays) => !relays.is_empty(),
        CoverageItems::Months(months) => months.iter().any(|month| month.relays_collected > 0),
    };
    // what an earlier collect asked stays here
    let collects = months.iter().chain(&relays).any(has_rows)
        || (q.collection().await?.roles).contains(&CollectionRole::Collect);
    let base = visit.at(Place::Coverage);
    let lists = Lists {
        of_page,
        months,
        relays,
        failed,
        collects,
        tables,
    };
    Ok(Html::of(&CoveragePage::new(
        base, &address, &filter, &lists,
    )))
}

/// The two lists of the page, each `None` on a page of the other one.
struct Lists {
    /// The relays of the page at most.
    of_page: u16,
    months: Option<CoverageDoc>,
    relays: Option<CoverageDoc>,
    /// In the place of one of the two, when its read failed.
    failed: Option<Html>,
    /// This installation reads relays, or did.
    collects: bool,
    tables: Tables,
}

/// The numbers of the months, the newest first: the table of their chart.
#[derive(Template)]
#[template(path = "coverage-months.html")]
struct Months {
    months: Vec<Month>,
}

/// One month with its two parts.
struct Month {
    month: String,
    /// The coverage of the relays in this month.
    href: String,
    is_low: bool,
    /// The month is not over.
    runs: bool,
    collected: u64,
    parts: Vec<Part>,
}

/// The two parts of the collected relays of a month.
fn parts(m: &MonthRelays) -> [Part; 2] {
    let part = |share, name, count| Part { share, name, count };
    let others = m.relays_collected.saturating_sub(m.relays_covered);
    [
        part(Of::Yes, "covered", m.relays_covered),
        part(Of::Unknown, "not covered", others),
    ]
}

/// The share of the collected relays that covered the newest month that is over.
fn answer(items: &[MonthRelays], yesterday: &str) -> Option<Html> {
    let last = last_month(yesterday)?;
    let of = items.iter().find(|item| item.month == last)?;
    let before = items.iter().skip_while(|item| item.month != last).nth(1);
    let share = |m: &MonthRelays| fmt::ratio(m.relays_covered, m.relays_collected);
    let low = if of.low_coverage {
        " (low coverage)"
    } else {
        ""
    };
    let answer = Answer {
        value: Some(fmt::share(share(of))),
        words: Html::text(&format!(
            "of the relays collected covered {}{low}",
            month_said(&of.month)
        )),
        change: before.map(|before| {
            #[derive(Template)]
            #[template(source = "{{ share }} in {{ month }}", ext = "html")]
            struct Before {
                share: Html,
                month: String,
            }
            Html::of(&Before {
                share: fmt::share(share(before)),
                month: month_said(&before.month),
            })
        }),
        also: vec![(
            fmt::number(of.relays_covered),
            format!("of {}", fmt::counted(of.relays_collected, "relay")),
        )],
    };
    Some(answer.into())
}

/// The months of low coverage of `months`, the newest first, and those in a row as one: "January 2026 to March 2026".
fn low_months<'a>(months: impl Iterator<Item = &'a MonthRelays>) -> Vec<String> {
    let months: Vec<&MonthRelays> = months.collect();
    let runs = months.chunk_by(|a, b| a.low_coverage == b.low_coverage);
    let low = runs.filter_map(|run| {
        let (last, first) = (run.first()?, run.last()?);
        last.low_coverage.then(|| match first.month == last.month {
            true => month_said(&last.month),
            false => format!(
                "{} to {}",
                month_said(&first.month),
                month_said(&last.month)
            ),
        })
    });
    low.collect()
}

/// The relays of each month as a column of two parts, the oldest month first, and their table.
fn of_months(items: &[MonthRelays], address: &Address, yesterday: &str) -> Option<Chart> {
    let (year, first) = items.last()?.month.split_once('-')?;
    let axis = Along::Months {
        year: year.parse().ok()?,
        month: first.parse().ok()?,
    };
    let plot = Plot {
        x: axis,
        period: "Month of the events",
        unit: "relays",
    };
    let closed = last_month(yesterday).unwrap_or_default();
    let columns: Vec<(bool, [Part; 2])> = items
        .iter()
        .rev()
        .map(|m| (m.month > closed, parts(m)))
        .collect();
    let series: Vec<Series<'_>> = (0..2)
        .filter_map(|i| {
            let part = columns.first()?.1.get(i)?;
            let value = |(runs, parts): &(bool, [Part; 2])| {
                let count = fmt::float(parts.get(i)?.count);
                Some(if *runs {
                    Drawn::SoFar(count)
                } else {
                    Drawn::Whole(count)
                })
            };
            Some(Series {
                name: part.name,
                values: columns.iter().filter_map(value).collect(),
            })
        })
        .collect();
    let frame = Frame {
        id: "months",
        what: "The collected relays by how they covered each month",
        is_narrow: false,
    };
    Some(Chart {
        numbers: Html::of(&Months {
            months: items
                .iter()
                .map(|m| month(m, address, m.month > closed))
                .collect(),
        }),
        ..chart::stacked(&frame, &plot, &series)
    })
}

fn month(m: &MonthRelays, address: &Address, runs: bool) -> Month {
    Month {
        href: address.to(
            PATH,
            &["by", "cursor", "limit", "since", "until"],
            &[("month", &m.month)],
        ),
        is_low: m.low_coverage,
        runs,
        collected: m.relays_collected,
        parts: parts(m).to_vec(),
        month: m.month.clone(),
    }
}

/// One relay, on its own page by one method.
struct Relay {
    relay: Html,
    method: &'static str,
    band: Html,
    /// Of a method, the share that it covered of the time that it was asked for; of a relay, how far back it is, with that
    /// share when a part is missing.
    covered: Option<Html>,
    stopped: Html,
}

/// The stopped windows of a method, the first ones by name.
#[derive(Template)]
#[template(
    source = r#"{% if first.is_empty() %}<span class="muted">none</span>{% endif %}{% for of in first %}{% if !loop.first %}, {% endif %}{% for months in of.months %}{% if loop.first %}<span class="nowrap">{{ of.outcome }} <span class="d">{{ months }}</span></span>{% else %}, <span class="d nowrap">{{ months }}</span>{% endif %}{% endfor %}{% endfor %}{% if more > 0 %} and {{ fmt::number(more) }} more{% endif %}{% if let Some(all) = all %}&nbsp;· {{ all }} in all{% endif %}{% if refused > 0 %}&nbsp;· {{ fmt::number(refused) }} refused {{ fmt::things(refused, "reading") }}{% endif %}"#,
    ext = "html"
)]
struct StoppedWindows {
    first: Vec<Stopped>,
    /// Those that the row leaves out.
    more: usize,
    /// The time of all of them, where it is under the months that name them.
    all: Option<Html>,
    refused: u64,
}

/// The stopped windows of a relay: how many, with the way to its readings, which say what stopped each.
#[derive(Template)]
#[template(
    source = r#"{% if windows == 0 && refused == 0 %}<span class="words muted">none</span>{% else %}{% if let Some(href) = readings %}<a href="{{ href }}">{{ fmt::number(windows) }}</a>{% else %}{{ fmt::number(windows) }}{% endif %}{% if all.is_some() || refused > 0 %} <span class="under">{% if let Some(all) = all %}{{ all }} in all{% endif %}{% if refused > 0 %}{% if all.is_some() %}&nbsp;· {% endif %}{{ fmt::number(refused) }} refused {{ fmt::things(refused, "reading") }}{% endif %}</span>{% endif %}{% endif %}"#,
    ext = "html"
)]
struct StoppedOf {
    windows: usize,
    /// The readings of the relay, where these pages have them.
    readings: Option<String>,
    /// As in `StoppedWindows`.
    all: Option<Html>,
    refused: u64,
}

/// Windows that no reading got through, one after the other with one outcome: the months of each.
struct Stopped {
    outcome: Html,
    months: Vec<String>,
}

fn stopped(windows: &[&Window]) -> Vec<Stopped> {
    let month = |second: u64| {
        let day = created_day(second);
        day.get(..7).unwrap_or(&day).to_owned()
    };
    let months = |window: &&Window| {
        let (from, to) = (month(window.t_from), month(window.t_to.saturating_sub(1)));
        if from == to {
            from
        } else {
            format!("{from} to {to}")
        }
    };
    let runs = windows.chunk_by(|a, b| a.outcome == b.outcome);
    let run = |run: &[&Window]| {
        Some(Stopped {
            outcome: state::read(run.first()?.outcome),
            months: run.iter().map(months).collect(),
        })
    };
    runs.filter_map(run).collect()
}

/// The relays with their bands on one axis.
#[derive(Template)]
#[template(path = "coverage-bands.html")]
struct Bands {
    key: Html,
    years: Html,
    rows: Vec<Relay>,
    /// All of one relay, whose page it is.
    is_one: bool,
}

/// The table of the relays with their bands: a row for each relay, whatever the method, or, with `is_one` on the page of
/// the one relay that they are of, for each of its methods.
pub(super) fn relays(
    context: &Context,
    items: &[RelayCoverage],
    axis: Period,
    is_one: bool,
) -> Html {
    struct Row<'a> {
        band: Band<'a>,
        relay: &'a RelayCoverage,
        method: &'static str,
        history: Option<HistoryReach>,
        windows: &'a [Window],
        covered: Option<f64>,
        refused: u64,
    }
    fn of_relay(relay: &RelayCoverage) -> Row<'_> {
        Row {
            band: Band::of_relay(relay),
            relay,
            method: "",
            history: Some(relay.history),
            windows: &relay.windows,
            covered: relay.covered_of_asked,
            refused: relay.refused,
        }
    }
    fn of_methods(relay: &RelayCoverage) -> impl Iterator<Item = Row<'_>> {
        relay.methods.iter().map(move |of| Row {
            band: Band::of_method(None, of.method, &of.windows),
            relay,
            method: state::method(of.method),
            history: None,
            windows: &of.windows,
            covered: of.covered_of_asked,
            refused: of.refused,
        })
    }
    let rows: Vec<Row<'_>> = if is_one {
        items.iter().flat_map(of_methods).collect()
    } else {
        items.iter().map(of_relay).collect()
    };
    let frame = Frame {
        id: "bands",
        what: "History asked for",
        is_narrow: false,
    };
    let texts = rows.iter().map(|row| {
        let windows = row
            .windows
            .iter()
            .filter(|w| w.outcome != ReadingOutcome::Complete);
        let all: Vec<&Window> = windows.collect();
        let time = row.band.stopped(axis);
        // where the months that name them say more than there is
        let time = (1..MONTH).contains(&time);
        let time = time.then(|| fmt::said(&fmt::lasted(row.band.stopped(axis))));
        let stopped = if is_one {
            Html::of(&StoppedWindows {
                first: stopped(all.get(..STOPPED).unwrap_or(&all)),
                more: all.len().saturating_sub(STOPPED),
                all: time,
                refused: row.refused,
            })
        } else {
            let readings = relay::whole(&row.relay.relay);
            let readings = readings.and_then(|url| relay::path(context, &url));
            Html::of(&StoppedOf {
                windows: all.len(),
                readings: readings.map(|path| format!("{path}?view=readings")),
                all: time,
                refused: row.refused,
            })
        };
        (relay::link(context, &row.relay.relay), stopped)
    });
    let texts: Vec<(Html, Html)> = texts.collect();
    let of_texts = texts
        .iter()
        .map(|(relay, stopped)| relay.as_str().len() + stopped.as_str().len());
    let taken: usize = of_texts.map(|bytes| bytes + ROW).sum();
    let room = (!is_one).then(|| ROOM.saturating_sub(taken));
    let bands: Vec<Band<'_>> = rows.iter().map(|row| row.band.clone()).collect();
    let drawn = chart::band_lines(&frame, axis, &bands, room);
    let rows = rows.iter().zip(texts).zip(drawn.lines);
    let rows = rows.map(|((row, (relay, stopped)), band)| Relay {
        relay,
        method: row.method,
        band,
        covered: match &row.history {
            None => row.covered.map(fmt::share),
            Some(history) => {
                let part = row.covered.filter(|share| num::is_part(*share));
                let part = part.map(|share| cells::with("{} of the asked time", fmt::share(share)));
                Some(cells::how_far(history, part))
            }
        },
        stopped,
    });
    Html::of(&Bands {
        rows: rows.collect(),
        key: drawn.key,
        years: drawn.years,
        is_one,
    })
}

/// The seconds of `created_at` that the bands stand on: those of the filter, else from the year of the oldest window to the
/// instant `as_of_ms` of the answer.
pub(super) fn axis(items: &[RelayCoverage], filter: &CoverageFilter, as_of_ms: i64) -> Period {
    let last = second_of(as_of_ms);
    let to = filter.until.map_or(last, |until| until.min(last));
    let windows = items.iter().flat_map(|item| &item.windows);
    let oldest = windows.map(|window| window.t_from).min().unwrap_or(to);
    let year = i64::try_from(oldest / DAY).map_or(0, |days| {
        let (year, ..) = fmt::civil(days);
        u64::try_from(fmt::first_day(year, 1)).unwrap_or_default() * DAY
    });
    let from = filter.since.unwrap_or(year.max(OLDEST));
    Period {
        from,
        // an axis has a length
        to: to.saturating_add(1).max(from.saturating_add(DAY)),
        is_last: to == last,
    }
}

fn second_of(ms: i64) -> u64 {
    u64::try_from(ms / 1_000).unwrap_or(0)
}

fn choices(address: &Address, filter: &CoverageFilter) -> Html {
    let mut choices = Filters::new(address, PATH, &["by", "cursor"]);
    // What the page has no list of, only while the filter has it.
    if let Some(relay) = &filter.relay {
        choices.only("relay", &relay.shown(), relay.as_str());
    }
    for (name, words) in SEVERAL {
        choices.several(name, words);
    }
    choices.more();
    choices.named(
        "method",
        "method",
        &METHODS.map(|m| (m.as_str(), state::method(m))),
    );
    choices.into()
}

#[derive(Template)]
#[template(path = "coverage.html")]
struct CoveragePage {
    page: Page,
    title: Html,
    collects: bool,
    range: Option<(Option<Html>, Option<Html>)>,
    /// The page with every time.
    all_times: String,
    answer: Option<Html>,
    failed: Option<Html>,
    /// The chart of the months; empty for none.
    months: Option<Html>,
    /// The months with low coverage, in words.
    low: String,
    earlier: Option<String>,
    /// The relays of the page; `None` on a page of the months.
    relays: Option<usize>,
    bands: Html,
    choices: Html,
    is_first: bool,
    first: String,
    next: Option<String>,
}

impl CoveragePage {
    /// The page over `base`, the frame of its reader.
    fn new(base: Page, address: &Address, filter: &CoverageFilter, lists: &Lists) -> CoveragePage {
        let doc = lists.months.as_ref().or(lists.relays.as_ref());
        let as_of_ms = doc.map_or(0, |doc| doc.page.as_of_ms);
        // the last day that is over
        let yesterday = created_day(second_of(as_of_ms).saturating_sub(DAY));
        let own_months = &["network", "state", "method", "relay", "limit", "cursor"];
        // On a page of its own each list has the parameters of the reader.
        let is_alone = lists.relays.is_none() && lists.failed.is_none();
        let months_json = base.context.json(match is_alone {
            true => address.to(JSON, &[], &[]),
            false => {
                let limit = MONTHS.to_string();
                address.to(JSON, own_months, &[("by", "month"), ("limit", &limit)])
            }
        });
        let limit = lists.of_page.to_string();
        let relays_json = address.to(JSON, &["by"], &[("limit", &limit)]);
        let relays_json = base.context.json(relays_json);
        let months: Option<&[MonthRelays]> = lists.months.as_ref().map(|doc| match &doc.items {
            CoverageItems::Months(items) => items.as_slice(),
            CoverageItems::Relays(_) => &[],
        });
        let day = yesterday.as_str();
        let chart = months.and_then(|items| of_months(items, address, day));
        // of the month that still runs the relays gave the first days alone
        let closed = last_month(day).unwrap_or_default();
        let shown = months.unwrap_or_default().iter();
        let low: Vec<String> = low_months(shown.filter(|m| m.month <= closed));
        let earlier = lists
            .months
            .as_ref()
            .and_then(|doc| doc.page.next.as_deref());
        let of_relays = lists.relays.as_ref();
        let items: &[RelayCoverage] = match of_relays.map(|doc| &doc.items) {
            Some(CoverageItems::Relays(items)) => items,
            _ => &[],
        };
        let axis = axis(items, filter, as_of_ms);
        let bands = relays(&base.context, items, axis, false);
        let next = of_relays.and_then(|doc| doc.page.next.as_deref());
        let mut sources = Vec::new();
        if lists.months.is_some() {
            sources.push(Source {
                json: months_json,
                ..Source::new(&["bb.reading"], as_of_ms)
            });
        }
        if of_relays.is_some() {
            sources.push(Source {
                json: relays_json,
                sql: items.first().and_then(sql),
                ..Source::new(&["bb.coverage"], as_of_ms)
            });
        }
        CoveragePage {
            title: Title {
                facts: vec![Html::text(
                    "A relay covers a month when this installation has read at least 90 % of the month there.",
                )],
                ..Title::at(Place::Coverage)
            }
            .into(),
            page: Page {
                as_of_ms: Some(as_of_ms),
                tables: lists.tables,
                numbers: chart.iter().map(|chart| chart.numbers.clone()).collect(),
                method: method(of_relays.map(|_| axis.from)),
                sources,
                share: Some(Share {
                    path: address.to(PATH, &["cursor", "limit"], &[]),
                    description: "How much of the history of each collected relay was asked for, \
                                  and with which result."
                        .to_owned(),
                }),
                ..base
            },
            collects: lists.collects,
            range: (filter.since.is_some() || filter.until.is_some()).then(|| {
                let day = |second: Option<u64>| second.map(|s| Html::text(&created_day(s)));
                (day(filter.since), day(filter.until))
            }),
            all_times: address.to(PATH, &["cursor", "month", "since", "until"], &[]),
            answer: months.and_then(|items| answer(items, day)),
            failed: lists.failed.clone(),
            low: low.join(", "),
            months: months.map(|_| chart.map(|chart| chart.figure).unwrap_or_default()),
            earlier: earlier
                .map(|next| address.to(PATH, own_months, &[("by", "month"), ("cursor", next)])),
            relays: of_relays.map(|_| items.len()),
            bands,
            choices: choices(address, filter),
            is_first: !address.has("cursor"),
            first: address.to(PATH, &["by", "cursor"], &[]),
            next: next.map(|next| address.to(PATH, &["by"], &[("cursor", next)])),
        }
    }

    fn unknown(&self, words: &str) -> Html {
        state::unknown(words)
    }
}

/// The windows of the first relay of the list by the method that covered the most of it: the view takes one of each.
fn sql(item: &RelayCoverage) -> Option<String> {
    let is_text = item.relay.contains(['\'', '\\', '…']);
    let share = |of: &MethodCoverage| of.covered_of_asked.unwrap_or_default();
    let most = item.methods.iter();
    let most = most.max_by(|a, b| share(a).total_cmp(&share(b)));
    let of = most.filter(|_| !is_text);
    of.map(|of| {
        format!(
            "SELECT t_from, t_to, kinds, readings\nFROM bb.coverage(relay = '{}', method = '{}', access = 'anon')\nORDER BY t_from",
            item.relay,
            of.method.as_str()
        )
    })
}

/// How the two lists are made. `from`: the first second of the bands.
fn method(from: Option<u64>) -> Vec<Html> {
    let mut lines: Vec<String> = [
        "A month is that of the date in the event (created_at).",
        "Collected: the relays that this installation read at any time since the start of the month, so an older month has \
         more.",
        "Covered: the readings of the relay got through at least 90 % of the month, for each kind that this installation \
         asks for. All of it is all that the relay gave: a relay can drop old events and not say so.",
        "Not covered: the readings got through less, or none asked. What such a relay has of the month is unknown.",
        "Low coverage: a month that fewer than 80 % of the relays covered.",
    ]
    .map(ToOwned::to_owned)
    .into();
    if let Some(from) = from {
        lines.push(format!(
            "Each band runs from {}, and a thin line marks each new year. A share is of the time asked for so far: \
             with none, no asked part is missing, which does not say that all of the past is asked.",
            created_day(from)
        ));
        lines.push(
            "Stopped windows: the times that were asked for and that no reading got to. The number leads to the readings \
             of the relay, which say what stopped each."
                .to_owned(),
        );
        lines.push(
            "The methods: history asks for the events of a time (NIP-01, req), a comparison of ids asks for the ids of a \
             time first and then for the events that are missing here (NIP-77, neg)."
                .to_owned(),
        );
    }
    lines.iter().map(|line| fmt::said(line)).collect()
}
