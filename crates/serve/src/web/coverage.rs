//! The coverage of the history (docs/spec/web.md#coverage): what part of the past each collected relay was asked for, and
//! with which result. The parameters are those of `/v1/coverage`: without `by` the page has its two lists, and with it
//! the one that it names.

use std::sync::Arc;

use askama::Template;
use axum::extract::{RawQuery, State};
use bigbrotr_core::doc::{
    CollectionRole, CoverageDoc, CoverageItems, MonthRelays, RelayCoverage, StatusDoc, Window,
};
use bigbrotr_core::session::Status;
use bigbrotr_core::time::{self, Axis, End, Time, created_day};
use bigbrotr_query::{By, CoverageFilter, ReadError, missing};

use super::address::Address;
use super::blocks::{Answer, Source, Title, failed};
use super::chart::{
    self, Axis as Along, Band, Chart, Frame, Part, Plot, Series, Share as Of, Tables,
    Value as Drawn,
};
use super::fmt;
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::relay;
use super::state::{self, Lens};
use crate::http::api::coverage::filter;
use crate::http::params::{self, Params};
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/coverage";
const JSON: &str = "/v1/coverage";

/// The months beside the relays; `by=month` has pages of them.
const MONTHS: u16 = 12;
/// The stopped windows in the row of a relay; the document has them all.
const STOPPED: usize = 3;
/// The oldest start of the axis that no filter asks for, 2020-01-01: no event was signed before that year, but an author
/// can write any date.
const OLDEST: u64 = 1_577_836_800;
/// The relays of a page that names no `limit`: each has a drawing, and the page keeps its bytes
/// (docs/spec/web.md#speed).
const RELAYS: u16 = 20;
const DAY: u64 = 86_400;

/// The filters of the relays: each value is a link. The first list of names takes several values.
const SEVERAL: [(&str, &[&str]); 2] = [
    ("network", &["clearnet", "tor", "i2p", "loki"]),
    ("state", &["active", "dormant", "blocked"]),
];
const METHODS: [&str; 2] = ["req", "neg"];

pub(super) async fn coverage(
    visit: Visit,
    State(app): State<Arc<App>>,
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
        asked.limit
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
    // Two lists beside each other: the one whose read failed has its notice while the other one is there. What the request has
    // wrong is the answer of the page.
    let (months, relays, failed) = match (months, relays) {
        (Ok(Some(months)), Err(e)) if is_of_read(&e) => {
            (Some(months), None, Some(failed("By relay", &e)))
        }
        (Err(e), Ok(Some(relays))) if is_of_read(&e) => {
            (None, Some(relays), Some(failed("By month", &e)))
        }
        (months, relays) => (months?, relays?, None),
    };
    let is_counted = |doc: &CoverageDoc| doc.complete_to.is_some();
    let (so_far, collects) = if months.iter().chain(&relays).any(is_counted) {
        (None, true)
    } else {
        // the months are counted once a day: before the first time the status says how far history is
        let status = app.installation.status().await.ok();
        let roles = q.collection().await?.roles;
        (status, roles.contains(&CollectionRole::Collect))
    };
    let base = visit.page("Coverage");
    let lists = Lists {
        months,
        relays,
        failed,
        so_far,
        collects,
        tables,
    };
    Ok(Html::of(&CoveragePage::new(
        base, &address, &filter, &lists,
    )))
}

/// The read failed, and nothing of the request is wrong (`400`) or not there (`404`).
fn is_of_read(e: &ReadError) -> bool {
    e.problem().status > 404
}

/// The two lists of the page, each `None` on a page of the other one.
struct Lists {
    months: Option<CoverageDoc>,
    relays: Option<CoverageDoc>,
    /// In the place of one of the two, when its read failed.
    failed: Option<Html>,
    /// The status, before the first complete day.
    so_far: Option<StatusDoc>,
    /// This installation reads relays, so a day will be complete.
    collects: bool,
    tables: Tables,
}

/// How far the history is before a day is complete.
fn so_far(status: &StatusDoc) -> Option<String> {
    let relays = &status.roles.collect.as_ref()?.relays;
    if relays.history == 0 {
        return Some("No relay is asked for its past yet.".to_owned());
    }
    Some(format!(
        "This installation has asked {} of {} for all that it wants of the past so far. It asks the others in turn.",
        fmt::count(relays.history_done.into()),
        fmt::counted(relays.history, "relay")
    ))
}

/// The numbers of the months, the newest first: the table of their chart.
#[derive(Template)]
#[template(path = "coverage-months.html")]
struct Months {
    months: Vec<Month>,
}

/// One month with its five parts.
struct Month {
    month: String,
    /// The coverage of the relays in this month.
    href: String,
    is_low: bool,
    collected: u64,
    parts: Vec<Part>,
    weighted: Option<Html>,
    events: Html,
}

/// The five parts of the collected relays of a month.
pub(super) fn parts(m: &MonthRelays) -> [Part; 5] {
    let part = |share, name, count| Part { share, name, count };
    [
        part(Of::Yes, "covered", m.relays_covered),
        part(Of::Partly, "partly", m.partial),
        part(Of::Unknown, "refused", m.refused),
        part(Of::Unknown, "paused", m.paused),
        part(Of::Unknown, "not asked", m.not_asked),
    ]
}

/// The month as days since 1970-01-01 of its first one, and its words, "November 2026".
fn month_said(month: &str) -> String {
    let read = month.split_once('-');
    let read = read.and_then(|(year, month)| Some((year.parse().ok()?, month.parse().ok()?)));
    read.map_or_else(
        || month.to_owned(),
        |(year, month)| fmt::month_said(year, month),
    )
}

/// The share of the collected relays that covered the newest month whose every day is counted.
fn answer(items: &[MonthRelays], complete_to: &str) -> Option<Html> {
    let last = super::home::last_month(complete_to)?;
    let of = items.iter().find(|item| item.month == last)?;
    let before = items.iter().skip_while(|item| item.month != last).nth(1);
    let share = |m: &MonthRelays| fmt::ratio(m.relays_covered, m.relays_collected);
    let low = if of.low_coverage {
        " (low coverage)"
    } else {
        ""
    };
    let answer = Answer {
        value: fmt::share(share(of)),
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

/// The relays of each month as a column of five parts, the oldest month first, and their table.
fn of_months(items: &[MonthRelays], address: &Address) -> Option<Chart> {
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
    let columns: Vec<[Part; 5]> = items.iter().rev().map(parts).collect();
    let series: Vec<Series<'_>> = (0..5)
        .filter_map(|i| {
            let part = columns.first()?.get(i)?;
            let values = columns.iter().filter_map(|parts| parts.get(i));
            Some(Series {
                name: part.name,
                values: values
                    .map(|part| Drawn::Whole(fmt::float(part.count)))
                    .collect(),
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
            months: items.iter().map(|m| month(m, address)).collect(),
        }),
        ..chart::stacked(&frame, &plot, &series)
    })
}

fn month(m: &MonthRelays, address: &Address) -> Month {
    Month {
        href: address.to(
            PATH,
            &["by", "cursor", "limit", "since", "until"],
            &[("month", &m.month)],
        ),
        is_low: m.low_coverage,
        collected: m.relays_collected,
        parts: parts(m).to_vec(),
        weighted: m.weighted_share.map(fmt::share),
        events: fmt::rounded(m.events),
        month: m.month.clone(),
    }
}

/// One relay by one method.
struct Relay {
    relay: Html,
    method: &'static str,
    band: Html,
    covered: Option<Html>,
    stopped: Vec<Stopped>,
    /// The stopped windows that the row leaves out.
    more: usize,
    refused: u64,
}

/// A window that no `ok` session covers: its status and the months it is of.
struct Stopped {
    status: Html,
    months: String,
}

fn stopped(window: &Window) -> Stopped {
    let status = match window.status {
        Status::Open => Lens::Open,
        status if status.covers_nothing() => Lens::Down,
        _ => Lens::Part,
    };
    let month = |second: u64| {
        let day = created_day(second);
        day.get(..7).unwrap_or(&day).to_owned()
    };
    let (from, to) = (month(window.t_from), month(window.t_to.saturating_sub(1)));
    Stopped {
        status: state::lens(status, window.status.as_str()),
        months: if from == to {
            from
        } else {
            format!("{from} to {to}")
        },
    }
}

/// The rows of the relays with the bands of one axis, their key and the years over them.
fn relays(
    context: &Context,
    items: &[RelayCoverage],
    axis: (u64, u64),
) -> (Vec<Relay>, Html, Html) {
    let bands: Vec<Band<'_>> = items
        .iter()
        .map(|item| Band {
            relay: Some(&item.relay),
            method: item.method,
            windows: &item.windows,
            covered: item.covered_share.unwrap_or_default(),
        })
        .collect();
    let frame = Frame {
        id: "bands",
        what: "History asked for",
        is_narrow: false,
    };
    let drawn = chart::band_lines(&frame, axis, &bands);
    let rows = items.iter().zip(drawn.lines).map(|(item, band)| {
        let windows = item.windows.iter().filter(|w| w.status != Status::Ok);
        let all: Vec<Stopped> = windows.map(stopped).collect();
        Relay {
            relay: relay::link(context, &item.relay),
            method: item.method.as_str(),
            band,
            covered: item.covered_share.map(fmt::share),
            more: all.len().saturating_sub(STOPPED),
            stopped: all.into_iter().take(STOPPED).collect(),
            refused: item.refused,
        }
    });
    (rows.collect(), drawn.key, drawn.years)
}

/// The seconds of `created_at` that the bands stand on: those of the filter, else from the year of the oldest window to
/// the end of the day that the tables are complete to.
fn axis(items: &[RelayCoverage], filter: &CoverageFilter, complete_to: &str) -> (u64, u64) {
    let last = match time::parse(complete_to, Axis::CreatedAt, End::Last) {
        Ok(Time::At(second)) => second,
        _ => 0,
    };
    let to = filter.until.map_or(last, |until| until.min(last));
    let windows = items.iter().flat_map(|item| &item.windows);
    let oldest = windows.map(|window| window.t_from).min().unwrap_or(to);
    let year = i64::try_from(oldest / DAY).map_or(0, |days| {
        let (year, ..) = fmt::civil(days);
        u64::try_from(fmt::first_day(year, 1)).unwrap_or_default() * DAY
    });
    let from = filter.since.unwrap_or(year.max(OLDEST));
    // an axis has a length
    (from, to.saturating_add(1).max(from.saturating_add(DAY)))
}

/// One filter of the relays with its values as links.
struct Choice {
    name: &'static str,
    values: Vec<Value>,
}

struct Value {
    text: String,
    href: String,
    is_on: bool,
    /// A word of the API, and not "all".
    is_word: bool,
}

fn choices(address: &Address, filter: &CoverageFilter) -> Vec<Choice> {
    let to = |name: &str, value: &str| address.to(PATH, &["by", "cursor"], &[(name, value)]);
    let all = |name: &str, is_on: bool| Value {
        text: "all".to_owned(),
        href: to(name, ""),
        is_on,
        is_word: false,
    };
    let word = |name: &str, text: &str, value: &str, is_on: bool| Value {
        text: text.to_owned(),
        href: to(name, value),
        is_on,
        is_word: true,
    };
    let given = |name: &'static str| -> Vec<&str> {
        let values = address.values(name).flat_map(|value| value.split(','));
        values.collect()
    };
    let mut choices = Vec::new();
    // What the page has no list of, only while the filter has it.
    if let Some(relay) = &filter.relay {
        let shown = relay.shown();
        choices.push(Choice {
            name: "relay",
            values: vec![
                all("relay", false),
                word("relay", &shown, relay.as_str(), true),
            ],
        });
    }
    for (name, words) in SEVERAL {
        let on = given(name);
        let mut values = vec![all(name, on.is_empty())];
        for text in words {
            // a link adds its value, or takes it away
            let is_on = on.contains(text);
            let mut with: Vec<&str> = on.iter().copied().filter(|v| v != text).collect();
            with.extend((!is_on).then_some(*text));
            values.push(word(name, text, &with.join(","), is_on));
        }
        choices.push(Choice { name, values });
    }
    let statuses = Status::ALL.into_iter().filter(|s| *s != Status::Open);
    let one = [
        ("method", METHODS.to_vec()),
        ("status", statuses.map(Status::as_str).collect()),
    ];
    for (name, words) in one {
        let on = given(name);
        let mut values = vec![all(name, on.is_empty())];
        values.extend(words.iter().map(|w| word(name, w, w, on.contains(w))));
        choices.push(Choice { name, values });
    }
    choices
}

#[derive(Template)]
#[template(path = "coverage.html")]
struct CoveragePage {
    page: Page,
    title: Html,
    /// Some list has a complete day.
    is_ready: bool,
    collects: bool,
    so_far: Option<String>,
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
    relays: Option<Vec<Relay>>,
    choices: Vec<Choice>,
    key: Html,
    years: Html,
    is_first: bool,
    first: String,
    next: Option<String>,
}

impl CoveragePage {
    /// The page over `base`, the frame of its reader.
    fn new(base: Page, address: &Address, filter: &CoverageFilter, lists: &Lists) -> CoveragePage {
        let doc = lists.months.as_ref().or(lists.relays.as_ref());
        let as_of_ms = doc.map_or(0, |doc| doc.page.as_of_ms);
        let complete_to = doc.and_then(|doc| doc.complete_to.clone());
        let own_months = &[
            "network", "state", "method", "status", "relay", "limit", "cursor",
        ];
        // On a page of its own each list has the parameters of the reader.
        let is_alone = lists.relays.is_none() && lists.failed.is_none();
        let months_json = base.context.json(match is_alone {
            true => address.to(JSON, &[], &[]),
            false => {
                let limit = MONTHS.to_string();
                address.to(JSON, own_months, &[("by", "month"), ("limit", &limit)])
            }
        });
        let limit = RELAYS.to_string();
        let limit = (!address.has("limit")).then_some(("limit", limit.as_str()));
        let relays_json = address.to(JSON, &["by"], limit.as_slice());
        let relays_json = base.context.json(relays_json);
        let months: Option<&[MonthRelays]> = lists.months.as_ref().map(|doc| match &doc.items {
            CoverageItems::Months(items) => items.as_slice(),
            CoverageItems::Relays(_) => &[],
        });
        let chart = months.and_then(|items| of_months(items, address));
        let day = complete_to.as_deref().unwrap_or_default();
        let low = months.unwrap_or_default().iter().filter(|m| m.low_coverage);
        let low: Vec<String> = low.map(|m| month_said(&m.month)).collect();
        let earlier = lists
            .months
            .as_ref()
            .and_then(|doc| doc.page.next.as_deref());
        let of_relays = lists.relays.as_ref();
        let items: &[RelayCoverage] = match of_relays.map(|doc| &doc.items) {
            Some(CoverageItems::Relays(items)) => items,
            _ => &[],
        };
        let axis = axis(items, filter, complete_to.as_deref().unwrap_or_default());
        let (rows, key, years) = relays(&base.context, items, axis);
        let next = of_relays.and_then(|doc| doc.page.next.as_deref());
        let mut sources = Vec::new();
        if lists.months.is_some() {
            sources.push(Source {
                json: months_json,
                ..Source::new(&["bb.coverage_month"], as_of_ms)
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
                kind: "Coverage".to_owned(),
                facts: vec![Html::text(
                    "how much of its past each relay was asked for, and what came of it",
                )],
                ..Title::default()
            }
            .into(),
            page: Page {
                as_of_ms: Some(as_of_ms),
                place: Some(Place::Coverage),
                tables: lists.tables,
                numbers: chart.iter().map(|chart| chart.numbers.clone()).collect(),
                method: method(complete_to.as_deref(), of_relays.map(|_| axis.0)),
                sources,
                share: Some(Share {
                    path: address.to(PATH, &["cursor", "limit"], &[]),
                    description: "How much of the history of each collected relay was asked for, \
                                  and with which result."
                        .to_owned(),
                }),
                ..base
            },
            is_ready: complete_to.is_some(),
            collects: lists.collects,
            so_far: lists.so_far.as_ref().and_then(so_far),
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
            relays: of_relays.map(|_| rows),
            choices: choices(address, filter),
            key,
            years,
            is_first: !address.has("cursor"),
            first: address.to(PATH, &["by", "cursor"], &[]),
            next: next.map(|next| address.to(PATH, &["by"], &[("cursor", next)])),
        }
    }

    fn unknown(&self, words: &str) -> Html {
        state::unknown(words)
    }

    fn first_count(&self) -> &'static str {
        missing::FIRST_COUNT
    }
}

/// The windows of the first relay of the list: the view takes one relay at a time.
fn sql(item: &RelayCoverage) -> Option<String> {
    let is_text = item.relay.contains(['\'', '\\', '…']);
    (!is_text).then(|| {
        format!(
            "SELECT t_from, t_to, sessions\nFROM bb.coverage(relay = '{}', method = '{}', access = 'anon')\nORDER BY t_from",
            item.relay,
            item.method.as_str()
        )
    })
}

/// How the two lists are counted. `from`: the first second of the bands.
fn method(complete_to: Option<&str>, from: Option<u64>) -> Vec<Html> {
    let Some(day) = complete_to else {
        return Vec::new();
    };
    let mut lines = vec![format!(
        "The lists are counted once a day, and complete to {day}."
    )];
    lines.extend(
        [
            "A month is that of the date in the event (created_at).",
            "Collected: the relays read at any time from the start of the month to the last complete day, so an older \
             month has more.",
            "Covered, partly, refused, paused, not asked: each collected relay is counted once, in the first of them that \
             holds for it. An ok session covers the month; a session covers a part of it; the relay refused; its host is \
             paused; no session asked yet. The five add up to collected.",
            "Weighted: the covered share with each relay weighted by its events of the three months before.",
            "Low coverage: a month whose covered share or weighted share is under 0.8. A number that rests on it says \
             so: these months are the denominators of the statistics.",
        ]
        .map(ToOwned::to_owned),
    );
    if let Some(from) = from {
        lines.push(format!(
            "Each band runs from {}, and a thin line marks each new year. Covered: the share of the asked time with an \
             ok session.",
            created_day(from)
        ));
    }
    lines.iter().map(|line| fmt::said(line)).collect()
}
