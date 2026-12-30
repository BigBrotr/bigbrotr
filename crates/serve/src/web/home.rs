//! The home (docs/spec/web.md#home): the universal box, the headline numbers with their change and their last periods, the
//! events of the last 30 days and the families of the month, and what changed; before the first complete month, what the
//! installation has so far, from its status. Each number is a field of one document; the page computes none.

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use bigbrotr_core::doc::{
    By, Change, CollectionRole, FirstCount, Headline, Last, MissingWord, Moved, Period,
    RelayCountsDoc, RelayScope, RelaysBy, RoleState, Seen, Sightings, StatsEventsDoc,
    StatsSummaryDoc, StatusDoc, StatusHour, StatusHoursDoc, SummaryItem,
};
use bigbrotr_core::time::{Axis as Along, Date, End, Time, created_day, parse};
use bigbrotr_core::unix_ms;
use bigbrotr_query::stats::{
    self, EventsAsk, GroupsAsk, Paging, Range, Since, Sort, SummaryAsk, When,
};
use bigbrotr_query::{KindsSoFar, ReadError, RelayFilter};

use super::blocks::{Notice, Source, Tile, Tiles, failed};
use super::chart::{self, Axis, Chart, Compared, Frame, Plot, Rank, Ranking, Tables, Value, Whole};
use super::fmt::{self, Reading, To};
use super::go;
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::movement;
use super::page::{Page, Place};
use super::question::{self, is_low_number};
use super::relay_cells as cells;
use crate::http::params::{self, Params};
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/";
const TITLE: &str = "The Nostr network as this installation sees it";

/// The pages that the home leads to at its end.
const WAYS: [Place; 7] = [
    Place::Relays,
    Place::Kinds,
    Place::Statistics,
    Place::Coverage,
    Place::Map,
    Place::Ranking,
    Place::About,
];
/// The largest kinds that the page names.
const KINDS: usize = 5;
/// The months of a small chart at most, and the days of the charts of days, the last closed one with them.
const MONTHS: i64 = 13;
const DAYS: i64 = 30;
/// The hours of the chart of hours at most.
const HOURS: usize = 24;
/// The changes that the page tells; the summary has them all.
const CHANGES: usize = 6;

pub(super) async fn home(
    visit: Visit,
    State(app): State<Arc<App>>,
    tables: Tables,
    mut p: Params,
) -> Result<Html, Problem> {
    p.one("tables", params::word::<String>);
    p.done()?;
    let (q, budget) = (visit.query(), visit.budget());
    let now_ms = unix_ms(std::time::SystemTime::now());
    let roles = q.collection().await?.roles;
    let collects = roles.contains(&CollectionRole::Collect);
    let only_checks = !collects && roles.contains(&CollectionRole::Census);
    let relays = RelayFilter::default();
    let up = q.relay_counts(&relays, RelaysBy::Health, budget);
    let months = async {
        let names = [Headline::EventsMonth, Headline::AuthorsMonth];
        match collects {
            true => match headlines(&visit, &names, None).await {
                Err(ReadError::NoStatistics(first)) => Ok((None, Some(first))),
                months => Ok::<_, Problem>((there(months)?, None)),
            },
            false => Ok((None, None)),
        }
    };
    let (up, months) = visit.both(up, months).await;
    let (months, first_count) = months?;
    let mut known = Known {
        collects,
        only_checks,
        months,
        first_count,
        ..Known::default()
    };
    known.up = known.unless_failed("The relays that are up", up);
    if let Some(day) = known.day().and_then(Date::parse_day) {
        let names = [Headline::EventsDay, Headline::RelaysAnswered];
        let days = headlines(&visit, &names, Some(day.days() + 1 - DAYS));
        let month = known.month();
        let families = async {
            match &month {
                Some(month) => Some(families(&visit, month).await),
                None => None,
            }
        };
        let (days, families) = visit.both(days, families).await;
        known.days = known.unless_failed("The events and the relays of the last 30 days", days);
        known.families =
            families.and_then(|read| known.unless_failed("The events of each family", read));
    }
    if only_checks {
        let from = now_ms.div_euclid(fmt::DAY_MS) - DAYS;
        let days = headlines(&visit, &[Headline::RelaysAnswered], Some(from)).await;
        known.days = known.unless_failed("The relays that answered in the last 30 days", days);
    }
    if known.month().is_none() {
        // Before the first complete month: what is here so far. A status that cannot be read takes no page away.
        let hours = async {
            // until the first closed day has its events, which stand there then
            if !collects || !known.of(Headline::EventsDay).is_empty() {
                return None;
            }
            app.installation.hours(Last::Day).await.ok()
        };
        let (status, sightings, hours) =
            tokio::join!(app.installation.status(), q.sightings(), hours);
        (known.status, known.sightings, known.hours) = (status.ok(), Some(sightings), hours);
        known.kinds = match q.largest_kinds(KINDS, budget).await {
            Err(ReadError::QueryTooBroad { .. }) => None,
            read => known.unless_failed("The largest kinds", read),
        };
    }
    if known.has_low() {
        // a status that cannot be read takes the line of the past away, and no page
        known.past = app.installation.status().await.ok().and_then(past);
    }
    let page = Page {
        tables,
        ..visit.page(TITLE)
    };
    Ok(Html::of(&HomePage::new(page, &known, now_ms)))
}

/// The document that the page is about, or `None` for one that is not there yet; any other error is the answer of the page.
fn there<T>(read: Result<T, ReadError>) -> Result<Option<T>, Problem> {
    match read {
        Ok(doc) => Ok(Some(doc)),
        Err(e) if is_absent(&e) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn is_absent(e: &ReadError) -> bool {
    matches!(e, ReadError::NotFound { .. } | ReadError::NoStatistics(_))
}

/// The headline numbers `names` as they were shown, of the periods that start from the day `since` on.
async fn headlines(
    visit: &Visit,
    names: &[Headline],
    since: Option<i64>,
) -> Result<StatsSummaryDoc, ReadError> {
    let ask = SummaryAsk {
        names: names.to_vec(),
        range: Range {
            since: since
                .and_then(|day| u16::try_from(day).ok())
                .map_or(Since::All, |day| Since::At(When::Day(day))),
            until: None,
        },
        as_of: None,
    };
    stats::summary(visit.query(), &ask, all(), visit.budget()).await
}

/// The events of the month `2026-11` by family, the most events first.
async fn families(visit: &Visit, month: &str) -> Result<StatsEventsDoc, ReadError> {
    let when = When::parse(month).ok();
    let ask = EventsAsk {
        range: Range {
            since: when.map_or(Since::Recent, Since::At),
            until: when,
        },
        groups: GroupsAsk {
            by: By::Family,
            ..GroupsAsk::default()
        },
        sort: Sort::Events,
        period: Some(Period::Month),
        without_disk: true,
        ..EventsAsk::default()
    };
    stats::events(visit.query(), &ask, all(), visit.budget()).await
}

/// One page with every item.
pub(super) fn all() -> Paging<'static> {
    Paging {
        limit: bigbrotr_query::filter::MAX_LIMIT,
        after: None,
    }
}

/// The first day of the month that is `months` months before the month of `day`.
pub(super) fn month_before(day: i64, months: i64) -> i64 {
    let (year, month, _) = fmt::civil(day);
    let at = year * 12 + month - 1 - months;
    fmt::first_day(at.div_euclid(12), at.rem_euclid(12) + 1)
}

/// The last month whose every day is complete, with the last complete day `day`.
pub(super) fn last_month(day: &str) -> Option<String> {
    let Ok(Time::At(last)) = parse(day, Along::CreatedAt, End::Last) else {
        return None;
    };
    let next = created_day(last.saturating_add(1));
    let (next, this) = (next.get(..7)?, day.get(..7)?);
    if next != this {
        return Some(this.to_owned());
    }
    let (year, month) = this.split_once('-')?;
    let (year, month): (u16, u8) = (year.parse().ok()?, month.parse().ok()?);
    Some(match month {
        1 => format!("{:04}-12", year.checked_sub(1)?),
        _ => format!("{year:04}-{:02}", month - 1),
    })
}

/// What the documents say.
#[derive(Default)]
struct Known {
    collects: bool,
    /// The census runs, and no collect: what is here is of the relays alone.
    only_checks: bool,
    up: Option<RelayCountsDoc>,
    /// The headline numbers of the last months, and of the last days; none before the first closed day.
    months: Option<StatsSummaryDoc>,
    /// When the first day is counted; none once the statistics have one.
    first_count: Option<FirstCount>,
    days: Option<StatsSummaryDoc>,
    /// The events of the last complete month.
    families: Option<StatsEventsDoc>,
    /// These only while there is no complete month.
    status: Option<StatusDoc>,
    /// The new events by hour, only while no day is closed.
    hours: Option<StatusHoursDoc>,
    sightings: Option<Sightings>,
    kinds: Option<KindsSoFar>,
    /// How much of the past is read, while that is why a coverage can be low.
    past: Option<String>,
    /// A notice for each block whose read failed.
    failed: Vec<Html>,
}

impl Known {
    /// The document of one block, or `None` for one that is not there: its notice says why where the read failed.
    fn unless_failed<T>(&mut self, of: &str, read: Result<T, ReadError>) -> Option<T> {
        match read {
            Ok(doc) => Some(doc),
            Err(e) => {
                self.failed
                    .extend((!is_absent(&e)).then(|| failed(Some(of), &e)));
                None
            }
        }
    }

    /// The periods of a headline, the oldest first.
    fn of(&self, name: Headline) -> Vec<&SummaryItem> {
        let docs = self.months.iter().chain(&self.days);
        let items = docs.flat_map(|doc| &doc.items);
        items
            .filter(|item| item.name == name && item.start.is_some())
            .collect()
    }

    /// The last complete month, `2026-11`.
    fn month(&self) -> Option<String> {
        let last = self.of(Headline::EventsMonth).pop()?;
        last.start.as_deref()?.get(..7).map(str::to_owned)
    }

    /// The last complete insert day.
    fn day(&self) -> Option<&str> {
        let doc = self.days.as_ref().or(self.months.as_ref())?;
        Some(&doc.complete.complete_to)
    }

    /// `9 December 2026`: the last day of the numbers, where the events by day end before it.
    fn ended(&self) -> Option<String> {
        let to = self.day()?;
        let last = self.of(Headline::EventsDay).pop()?.start.as_deref()?;
        (last < to).then(|| question::said(to))
    }

    /// What the page shows as it was a day before, because the job of the last day has not counted it yet.
    fn to_come(&self) -> Vec<&'static str> {
        let docs = self.months.iter().chain(&self.days);
        let missing: Vec<&(String, MissingWord)> = docs.flat_map(|doc| &doc.missing.0).collect();
        let is_to_come = |name: Headline| {
            let word = missing.iter().find(|(path, _)| path == name.as_str());
            word.is_some_and(|(_, word)| word.is_to_come()) && !self.of(name).is_empty()
        };
        [
            (Headline::EventsMonth, "the events of the months"),
            (Headline::AuthorsMonth, "the keys"),
            (Headline::EventsDay, "the events of the days"),
            (Headline::RelaysAnswered, "the relays that answered"),
        ]
        .into_iter()
        .filter(|(name, _)| is_to_come(*name))
        .map(|(_, what)| what)
        .collect()
    }

    fn seen(&self) -> Option<&Seen> {
        self.status.as_ref()?.seen.as_ref()
    }

    /// The events that the record has got, from relays and imports; none where it has none.
    fn stored(&self) -> Option<u64> {
        self.status.as_ref()?.stored.filter(|stored| *stored > 0)
    }

    /// A number of the page, or the one that it is read against, is of a month of low coverage.
    fn has_low(&self) -> bool {
        let months = [Headline::EventsMonth, Headline::AuthorsMonth];
        months.iter().any(|name| has_low_mark(&self.of(*name)))
    }

    /// No role asks a relay.
    fn only_imports(&self) -> bool {
        !self.collects && !self.only_checks
    }

    /// No event is stored.
    fn is_empty(&self) -> bool {
        let has_kinds = self.kinds.as_ref().is_some_and(|k| !k.kinds.is_empty());
        // the days of an installation that only checks are of its relays
        let has_days = self.collects && self.day().is_some();
        !has_days && self.stored().is_none() && !has_kinds
    }
}

/// What an installation with no complete month has so far.
struct SoFar {
    /// Nothing is collected, so the kinds are those of a record from before or from an import.
    is_stored: bool,
    since: Option<Html>,
    kinds: Vec<Kind>,
    /// The numbers of the kinds are no exact counts.
    is_about: bool,
    history: Option<String>,
}

struct Kind {
    kind: u16,
    name: &'static str,
    events: Html,
    href: String,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    page: Page,
    /// What BigBrotr does, and from how many relays this installation collects.
    does: String,
    field: Html,
    tiles: Option<Html>,
    /// What a number of the tiles has to have beside it: which are of the day before, and what low coverage is.
    beside: Vec<Html>,
    so_far: Option<SoFar>,
    /// The new events by hour, and since when.
    hours: Option<(Html, Html)>,
    /// The events of the last days.
    days: Option<Html>,
    /// The families of the month, and that month in words.
    families: Option<(Html, String)>,
    changes: Vec<Html>,
    notices: Vec<Html>,
}

impl HomePage {
    fn new(base: Page, known: &Known, now_ms: i64) -> HomePage {
        let context = &base.context;
        let mut numbers = Vec::new();
        let mut tiles = Vec::new();
        for (name, id, label, path) in [
            (
                Headline::EventsMonth,
                "events-month",
                "Events seen",
                "/stats/events",
            ),
            (
                Headline::AuthorsMonth,
                "keys-month",
                "Keys that signed an event",
                "/stats/authors",
            ),
        ] {
            if let Some((tile, table)) = headline(context, &known.of(name), id, label, path) {
                tiles.push(tile);
                numbers.push(table);
            }
        }
        let stored = known.status.as_ref().zip(known.stored());
        let stored = stored.map(|(status, stored)| stored_tile(context, known, status, stored));
        // the first number is that of what the installation does
        let (first, later) = if known.only_checks {
            (None, stored)
        } else {
            (stored, None)
        };
        tiles.extend(first);
        if let Some(mut tile) = known.up.as_ref().and_then(|doc| up_tile(context, doc)) {
            let answered = days(&known.of(Headline::RelaysAnswered));
            if let Some((plot, values)) = answered.filter(|(_, values)| values.len() > 1) {
                let frame = Frame {
                    id: "relays-answered",
                    what: "Relays that answered, by day",
                    is_narrow: false,
                };
                let chart = chart::small(
                    &frame,
                    &Plot {
                        unit: "relays",
                        ..plot
                    },
                    &values,
                );
                tile.chart = Some(chart.figure);
                numbers.push(chart.numbers);
            }
            tiles.push(tile);
        }
        tiles.extend(later);
        let by_hour = known.hours.as_ref().zip(known.seen());
        let by_hour = by_hour.and_then(|(hours, seen)| by_hour_of(hours, seen));
        numbers.extend(by_hour.iter().map(|(_, chart)| chart.numbers.clone()));
        let by_day = days(&known.of(Headline::EventsDay)).map(|(plot, values)| {
            let frame = Frame {
                id: "events-day",
                what: "Events seen by day",
                is_narrow: true,
            };
            chart::columns(&frame, &plot, &values)
        });
        numbers.extend(by_day.iter().map(|chart| chart.numbers.clone()));
        let families = known.families.as_ref().zip(known.month());
        let families = families
            .and_then(|(doc, month)| Some((ranked(context, doc, &month)?, month_said(&month))));

        let as_of_ms = known.up.as_ref().map_or(now_ms, |doc| doc.as_of_ms);
        let scope = if known.only_checks {
            "&scope=known"
        } else {
            ""
        };
        let mut json = vec![format!("/v1/relays/count?by=health{scope}")];
        if known.status.is_some() && context.reader.is_ops() {
            json.push("/v1/status".to_owned());
            json.extend(by_hour.as_ref().map(|_| "/v1/status/hours".to_owned()));
        }
        let stats = known.months.iter().chain(&known.days);
        json.extend(stats.map(summary_path));
        if let Some(month) = known.families.as_ref().and(known.month()) {
            json.push(format!(
                "/v1/stats/events?by=family&period=month&month={month}&sort=events"
            ));
        }
        let views: &[&str] = if known.months.is_some() {
            &["PostgreSQL: relays", "bigbrotr.headline_log", "bb.kind_day"]
        } else if known.only_checks && known.days.is_some() {
            &["PostgreSQL: relays, status rows", "bigbrotr.headline_log"]
        } else {
            &["PostgreSQL: relays, status rows", "bb.event"]
        };
        let is_first = known.month().is_none();
        let so_far = is_first.then(|| so_far(context, known)).flatten();
        let changes = known.months.iter().flat_map(|doc| &doc.changes);
        let to_come = known.day().zip(Some(known.to_come()));
        let to_come = to_come.filter(|(_, what)| !what.is_empty());
        let to_come = to_come.map(|(day, what)| {
            let day = question::said(day);
            fmt::said(&format!(
                "Not counted up to {day} yet: {}.",
                what.join(", ")
            ))
        });
        let low = known.has_low().then(|| match &known.past {
            Some(past) => fmt::said(&format!(
                "{} The past is still being read: {past}.",
                fmt::LOW
            )),
            None => fmt::said(fmt::LOW),
        });
        // the setting is for who can change it
        let level = (known.only_checks && context.reader.is_ops()).then(|| fmt::said(LEVEL));
        HomePage {
            does: does(known),
            beside: to_come.into_iter().chain(low).chain(level).collect(),
            field: go::field("", Some("Open an event, an author, a relay or a kind")),
            tiles: (!tiles.is_empty()).then(|| {
                let what = "The headline numbers";
                Tiles { what, tiles }.into()
            }),
            so_far,
            hours: by_hour.map(|(head, chart)| (head, chart.figure)),
            days: by_day.map(|chart| {
                Html::of(&Days {
                    figure: chart.figure,
                    ended: known.ended(),
                })
            }),
            families,
            changes: sentences(context, changes),
            notices: notice(known, now_ms)
                .into_iter()
                .chain(known.failed.iter().cloned())
                .collect(),
            page: Page {
                as_of_ms: Some(as_of_ms),
                numbers,
                method: method(known),
                sources: vec![Source::new(views, as_of_ms)],
                json,
                own_box: true,
                no_events: known.is_empty(),
                share: Some(Share {
                    path: PATH.to_owned(),
                    description: "How large and how alive the Nostr network is, as this \
                                  installation sees it."
                        .to_owned(),
                }),
                ..base
            },
        }
    }
}

/// Why an installation that checks relays has no event.
const LEVEL: &str = "Every kind is skip in [collect] of the configuration, so no event is collected. With a level for a kind \
                     it collects.";

/// The line under the title, for a reader who has seen neither the project nor this installation: what BigBrotr is, and
/// what this one does.
fn does(known: &Known) -> String {
    let relays = known.up.as_ref().map(|doc| doc.total);
    let here = match relays {
        _ if known.only_imports() => "asks no relay: it shows what was imported.".to_owned(),
        Some(0) if known.collects => "has found no relay yet.".to_owned(),
        Some(relays) if known.collects => {
            format!("collects from {}.", fmt::counted(relays, "relay"))
        }
        // the count could not be read
        None if known.collects => "collects from the relays that it finds.".to_owned(),
        // the registry has relays that the census never asks: an alias, a blocked one
        _ => "checks relays and collects no events.".to_owned(),
    };
    format!(
        "BigBrotr reads public Nostr relays, keeps their events and counts them. This installation {here}"
    )
}

/// How much of the past is read, while a relay is not done: "12 of 92 relays done, 30 begun".
fn past(status: StatusDoc) -> Option<String> {
    let relays = &status.roles.collect.as_ref()?.relays;
    let is_done = u64::from(relays.history_done) >= relays.collected();
    (!is_done).then(|| relays.history_words(fmt::count))
}

/// What the numbers count, where the page has them.
fn method(known: &Known) -> Vec<Html> {
    let Some(day) = known.day() else {
        return Vec::new();
    };
    let line = format!("The numbers are counted once a day, and complete to {day}.");
    if !known.collects {
        return vec![fmt::said(&line)];
    }
    // where a number of the page has the mark, the line under the numbers says it
    let low = (!known.has_low()).then(|| fmt::LOW.to_owned());
    let lines = [
        line,
        "Events seen: each event counts once, in the month or the day that its author wrote in it (created_at), however \
         many relays had it."
            .to_owned(),
        "Keys: a key with an event of the month, once. One person can hold many keys. The keys that sign one event, as \
         those of gift wraps do, are left out."
            .to_owned(),
        fmt::CHANGE.to_owned(),
    ];
    let lines = lines.into_iter().chain(low);
    lines.map(|line| fmt::said(&line)).collect()
}

/// The address of the document of the same headlines.
fn summary_path(doc: &StatsSummaryDoc) -> String {
    let names: Vec<&str> = doc
        .params
        .name
        .iter()
        .flatten()
        .map(|name| name.as_str())
        .collect();
    let since = doc.range.since.as_deref().unwrap_or("all");
    format!("/v1/stats/summary?name={}&since={since}", names.join(","))
}

/// `November 2026`, from `2026-11`.
pub(super) fn month_said(month: &str) -> String {
    match fmt::first_of(month) {
        Some(day) => {
            let (year, month, _) = fmt::civil(day);
            fmt::month_said(year, month)
        }
        None => month.to_owned(),
    }
}

/// The day of a period, days since 1970-01-01.
fn start(item: &SummaryItem) -> Option<i64> {
    Date::parse_day(item.start.as_deref()?).map(|day| day.days())
}

/// A value of the log as a chart draws it.
fn value(item: Option<&&SummaryItem>) -> Value {
    let Some(item) = item else {
        return Value::None(MissingWord::NotRecorded.label());
    };
    if is_low_number(item) {
        Value::Low(item.last.value.0)
    } else {
        Value::Whole(item.last.value.0)
    }
}

fn is_low_at(items: &[&SummaryItem], start: &str) -> bool {
    let of = |item: &&&SummaryItem| item.start.as_deref() == Some(start);
    items
        .iter()
        .find(of)
        .is_some_and(|item| is_low_number(item))
}

/// The number of the last period, or the one that it is read against, says "low coverage".
fn has_low_mark(items: &[&SummaryItem]) -> bool {
    let Some(last) = items.last() else {
        return false;
    };
    let before = last.compared.as_ref();
    is_low_number(last) || before.is_some_and(|before| is_low_at(items, &before.start))
}

/// The tile of a number of a month with its months, and their table; none before the first complete month.
fn headline(
    context: &Context,
    items: &[&SummaryItem],
    id: &'static str,
    label: &str,
    path: &str,
) -> Option<(Tile, Html)> {
    let (first, last) = (items.first()?, *items.last()?);
    let of = |item: &SummaryItem| {
        let (year, month, _) = fmt::civil(start(item)?);
        Some((year, month))
    };
    let ((year, month), (last_year, last_month)) = (of(first)?, of(last)?);
    let months = ((last_year - year) * 12 + last_month - month).min(MONTHS - 1);
    let from = month_before(start(last)?, months);
    let values = (0..=months).map(|k| {
        let day = month_before(from, -k);
        value(items.iter().find(|item| start(item) == Some(day)))
    });
    let (year, month, _) = fmt::civil(from);
    let plot = Plot {
        x: Axis::Months { year, month },
        period: "Month",
        unit: "",
    };
    let frame = Frame {
        id,
        what: label,
        is_narrow: false,
    };
    let chart = chart::small(&frame, &plot, &values.collect::<Vec<_>>());
    let low = if is_low_number(last) {
        " (low coverage)"
    } else {
        ""
    };
    let count = fmt::whole(last.last.value.0);
    let change = last.compared.as_ref().map(|before| {
        let day = Date::parse_day(&before.start).map(|day| fmt::civil(day.days()));
        let month = day.map_or("", |(_, month, _)| fmt::month_name(month));
        let low_before = is_low_at(items, &before.start);
        let has_changed = last.coverage_changed == Some(true);
        let reading = Reading::of((low_before, is_low_number(last)), has_changed);
        fmt::against(count, fmt::whole(before.value.0), month, reading)
    });
    let tile = Tile {
        href: context.to(path, "?period=month"),
        change,
        chart: Some(chart.figure),
        ..Tile::of(
            Html::text(&format!(
                "{label}, {}{low}",
                fmt::month_said(last_year, last_month)
            )),
            fmt::rounded(count),
        )
    };
    Some((tile, chart.numbers))
}

/// The days of a headline as a chart takes them, from its first one to its last one.
fn days(items: &[&SummaryItem]) -> Option<(Plot<'static>, Vec<Value>)> {
    let (first, last) = (start(items.first()?)?, start(items.last()?)?);
    let values =
        (first..=last).map(|day| value(items.iter().find(|item| start(item) == Some(day))));
    let plot = Plot {
        x: Axis::Days { first },
        period: "Day",
        unit: "events",
    };
    Some((plot, values.collect()))
}

/// The chart of the days, and why it ends before the day that the page names as its last one.
#[derive(Template)]
#[template(
    source = r#"{{ figure }}{% if let Some(day) = ended %}<p class="cap">The events of {{ day }} are not counted here yet.</p>{% endif %}"#,
    ext = "html"
)]
struct Days {
    figure: Html,
    ended: Option<String>,
}

/// The families of the month with their part of its events.
fn ranked(context: &Context, doc: &StatsEventsDoc, month: &str) -> Option<Html> {
    let items = doc.items.as_ref().filter(|items| !items.is_empty())?;
    let link = |family: &str| {
        let query = format!("?period=month&month={month}&family={family}");
        context.to("/stats/events", &query)
    };
    let named: Vec<(&str, Option<String>, u64)> = items
        .iter()
        .filter_map(|item| {
            let family = item.group.family?;
            Some((family.name(), link(family.as_str()), item.numbers.events))
        })
        .collect();
    let rows: Vec<Rank<'_>> = named
        .iter()
        .map(|(name, link, value)| Rank {
            counted: None,
            name,
            link: link.as_deref(),
            value: *value,
            before: None,
        })
        .collect();
    let frame = Frame {
        id: "families",
        what: "Events by family of kinds",
        is_narrow: false,
    };
    let ranking = Ranking {
        things: "Family",
        unit: "Events",
        whole: Whole::Parts(["family", "families"]),
        rows: 8,
        compared: Compared::Nothing,
    };
    Some(chart::ranked(&frame, &ranking, &rows).figure)
}

/// The first changes that the page has a sentence for: those of a number that it does not show take no place.
fn sentences<'a>(context: &Context, changes: impl Iterator<Item = &'a Change>) -> Vec<Html> {
    let told = changes.filter_map(|change| told(context, change));
    told.take(CHANGES).collect()
}

/// A change behind the newest numbers in one sentence, which leads to the page of the number.
fn told(context: &Context, change: &Change) -> Option<Html> {
    #[derive(Template)]
    #[template(
        source = r#"{{ lead }} {% if let Some(href) = href %}<a href="{{ href }}">{{ what }}</a>{% else %}{{ what }}{% endif %}{{ rest }}"#,
        ext = "html"
    )]
    struct Told {
        lead: &'static str,
        what: Html,
        href: Option<String>,
        rest: Html,
    }
    let day = Date::parse_day(&change.start)?;
    let (year, month, _) = fmt::civil(day.days());
    let start = change.start.get(..7)?;
    let month = fmt::month_said(year, month);
    let (before, last) = (change.before.value.0, change.last.value.0);
    let of_month = |path: &str| context.to(path, &format!("?period=month&until={start}"));
    let (what, href) = match (change.what, change.name) {
        (Moved::CoverageFell, _) => {
            let rest = format!(
                ": {:.1} % covered it, {:.1} % the month before.",
                last * 100.0,
                before * 100.0
            );
            return Some(Html::of(&Told {
                lead: "Fewer relays gave",
                what: fmt::said(&format!("their events of {month}")),
                href: context.to("/coverage", &format!("?month={start}")),
                rest: fmt::said(&rest),
            }));
        }
        (Moved::Revised, Some(Headline::EventsMonth)) => {
            (format!("events of {month}"), of_month("/stats/events"))
        }
        (Moved::Revised, Some(Headline::AuthorsMonth)) => (
            format!("keys that signed an event in {month}"),
            of_month("/stats/authors"),
        ),
        (Moved::Revised, Some(Headline::EventsDay)) => (
            format!("events of {}", fmt::day_said(day.days())),
            context.to("/stats/events", &format!("?until={}", change.start)),
        ),
        // the page has no such number
        (Moved::Revised, _) => return None,
    };
    let verb = if last > before { "rose" } else { "fell" };
    let count = |value: f64| fmt::count(fmt::whole(value));
    let rest = format!(
        " {verb} from {} to {} after they were first counted.",
        count(before),
        count(last)
    );
    Some(Html::of(&Told {
        lead: "The",
        what: fmt::said(&what),
        href,
        rest: fmt::said(&rest),
    }))
}

/// The line under a number that is not of the network yet.
fn since(seen: &Seen, as_of_ms: i64) -> Html {
    #[derive(Template)]
    #[template(source = "so far, since {{ at }}", ext = "html")]
    struct Since {
        at: Html,
    }
    let at = began(seen.since_ms, as_of_ms);
    Html::of(&Since { at })
}

/// `08:33 UTC`, with the date from the second day on.
fn began(at_ms: i64, as_of_ms: i64) -> Html {
    match fmt::day_of(at_ms) == fmt::day_of(as_of_ms) {
        true => fmt::said(&format!("{} UTC", fmt::clock(at_ms, To::Minute))),
        false => fmt::instant(at_ms, To::Minute),
    }
}

/// The new events by hour with their period in words: since the first start, or the last 24 hours. `None` before the first
/// row of an hour.
fn by_hour_of(doc: &StatusHoursDoc, seen: &Seen) -> Option<(Html, Chart)> {
    #[derive(Template)]
    #[template(
        source = "New events by hour, {% if let Some(at) = at %}since {{ at }}{% else %}the last <span class=\"d\">24</span> hours{% endif %}",
        ext = "html"
    )]
    struct ByHour {
        at: Option<Html>,
    }
    // maintain can have written rows for hours before the first event
    let is_before = |(k, item): &(i64, &StatusHour)| {
        item.events.is_none() && doc.from_ms + k * doc.step_ms <= seen.since_ms
    };
    let before = (1..).zip(&doc.items).take_while(is_before).count();
    let mut own = doc.clone();
    own.items.drain(..before);
    own.from_ms += i64::try_from(before).unwrap_or(0) * doc.step_ms;
    own.items.iter().find(|item| item.events.is_some())?;
    let is_day = doc.items.len() == HOURS && doc.from_ms > seen.since_ms;
    let at = (!is_day).then(|| began(seen.since_ms.max(doc.from_ms), doc.as_of_ms));
    Some((Html::of(&ByHour { at }), movement::events(&own).chart))
}

/// The events that the record has got, with the one count of their sightings and how fast they come.
fn stored_tile(context: &Context, known: &Known, status: &StatusDoc, stored: u64) -> Tile {
    let collect = status.roles.collect.as_ref();
    let rate = collect
        .filter(|collect| collect.state == RoleState::Running)
        .map(|collect| {
            let rate = collect.ingest.events_per_s;
            fmt::said(&format!("{rate:.1} new events a second now"))
        });
    let on_relays = known.sightings.as_ref().and_then(|of| {
        let until = of.as_of.as_deref().map(|day| format!(" up to {day}"));
        let until = until.unwrap_or_default();
        let (most, count) = of.number()?;
        let count = fmt::count(count);
        Some(fmt::said(&format!(
            "on relays: {most}{count} sightings{until}"
        )))
    });
    let label = match status.seen {
        None => "Events imported",
        _ => "Events stored",
    };
    Tile {
        href: context.to("/events", ""),
        lines: status
            .seen
            .iter()
            .map(|seen| since(seen, status.as_of_ms))
            .chain(on_relays)
            .chain(rate)
            .collect(),
        ..Tile::of(Html::text(label), fmt::number(stored))
    }
}

/// The largest kinds and how far the past of the relays is read.
fn so_far(context: &Context, known: &Known) -> Option<SoFar> {
    let seen = known.seen();
    let found = known.kinds.as_ref();
    let kinds = found.into_iter().flat_map(|found| &found.kinds);
    let kinds: Vec<Kind> = kinds
        .map(|of| Kind {
            kind: of.kind,
            name: bigbrotr_core::Kind(of.kind).name(),
            events: fmt::rounded(of.count),
            href: context
                .kind(of.kind)
                .unwrap_or_else(|| format!("/events?kinds={}", of.kind)),
        })
        .collect();
    let status = known.status.as_ref();
    let collect = status.and_then(|status| status.roles.collect.as_ref());
    let history = collect.map(|collect| &collect.relays);
    let history = history.filter(|relays| relays.history > 0);
    let history = history.map(|relays| relays.history_words(fmt::count));
    let as_of_ms = status.map_or(0, |status| status.as_of_ms);
    (!kinds.is_empty() || seen.is_some()).then(|| SoFar {
        is_stored: !known.collects,
        since: seen.map(|seen| since(seen, as_of_ms)),
        is_about: found.is_some_and(|found| found.is_about),
        kinds,
        history,
    })
}

/// `None` while the census judges no relay, which is no zero: it is off or gone, or its first round has not ended.
fn up_tile(context: &Context, doc: &RelayCountsDoc) -> Option<Tile> {
    let [up, down, unknown] = cells::by_health(doc);
    if up + down == 0 {
        return None;
    }
    let is_known = doc.scope == RelayScope::Known;
    // the total has relays that no check has judged yet, so the words of the census stand in a line of their own
    let (of_these, by_census, rest) = match is_known {
        true => (
            " known",
            Some(Html::text("checked by the census")),
            "&scope=known",
        ),
        false => ("", None, ""),
    };
    let words = format!(
        "of {}{of_these}, {} down{}",
        fmt::count(doc.total),
        fmt::count(down),
        cells::and_not_judged(unknown)
    );
    Some(Tile {
        href: context.to("/relays", &format!("?health=up{rest}")),
        lines: std::iter::once(fmt::said(&words))
            .chain(by_census)
            .collect(),
        ..Tile::of(Html::text("Relays up, now"), fmt::number(up))
    })
}

/// What stands in the place of the numbers that this installation does not have.
fn notice(known: &Known, now_ms: i64) -> Option<Html> {
    let note = |lead: &str, lines: Vec<Html>| {
        Notice {
            lead: lead.to_owned(),
            lines,
            ..Notice::default()
        }
        .into()
    };
    // the line under the title says what this installation does
    if !known.collects {
        return None;
    }
    if let Some(day) = known.day() {
        return question::behind(day, now_ms);
    }
    if known.is_empty() {
        return Some(note(
            "No event is stored yet",
            vec![Html::text(
                "The first events usually arrive within seconds of the first connection to a relay. Load this page \
                 again in a minute.",
            )],
        ));
    }
    let first = known.first_count.as_ref();
    let failed = first.is_some_and(|first| first.failed.is_some());
    if let Some(first) = first.filter(|_| failed) {
        return Some(note(
            "One of the first counts failed",
            vec![fmt::said(&format!(
                "The numbers on this page are what this installation has so far, not yet numbers of the network. {}.{}",
                first.when(),
                match first.is_in_doubt() {
                    true => "",
                    false => " The others come here one after the other.",
                }
            ))],
        ));
    }
    let at = first.and_then(|first| first.at_ms);
    let next = match first.filter(|first| first.is_in_doubt()) {
        Some(first) => fmt::sentence(&first.when()),
        None if let Some(at) = at => format!(
            "A day is counted after midnight UTC: come back at {} UTC.",
            fmt::moment(at, To::Minute)
        ),
        None => {
            "The days that ended are being counted now: the numbers come here one after the other."
                .to_owned()
        }
    };
    Some(note(
        "No day is counted here yet",
        vec![fmt::said(&format!(
            "The numbers on this page are what this installation has so far, not yet numbers of the network. {next}"
        ))],
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::html::read;
    use super::*;

    // Property: the last complete month is the month of the last complete day only when that day ends it, also over the
    // end of a year and in a leap year. Source of truth: the calendar.
    #[test]
    fn a_month_is_complete_with_its_last_day() {
        for (day, month) in [
            ("2026-12-08", "2026-11"),
            ("2026-11-30", "2026-11"),
            ("2026-11-29", "2026-10"),
            ("2027-01-01", "2026-12"),
            ("2028-02-28", "2028-01"),
            ("2028-02-29", "2028-02"),
        ] {
            assert_eq!(last_month(day).as_deref(), Some(month), "{day}");
        }
    }

    // Property: the line under the title says what this installation does: it collects from its relays, it checks relays, or
    // it asks none and holds imported data; a number that is not known is not said as 0, and no notice says it again. Source
    // of truth: docs/spec/web.md#home and #states ("Monitor only", "Import only").
    #[test]
    fn the_line_says_what_an_installation_does() {
        let of = |collects: bool, only_checks: bool| Known {
            collects,
            only_checks,
            ..Known::default()
        };
        let (reads, checks, imports) = (of(true, false), of(false, true), of(false, false));
        let says = |known: &Known| {
            does(known)
                .split("This installation ")
                .nth(1)
                .unwrap()
                .to_owned()
        };
        assert_eq!(says(&reads), "collects from the relays that it finds.");
        assert_eq!(says(&checks), "checks relays and collects no events.");
        // the relays of the registry: an alias and a blocked one, which nobody checks, are two of them
        let counts = include_str!("../../../core/tests/golden/relay_counts-1.json");
        let known = Known {
            up: Some(serde_json::from_str(counts).unwrap()),
            ..of(false, true)
        };
        assert_eq!(says(&known), says(&checks));
        assert_eq!(says(&imports), "asks no relay: it shows what was imported.");
        assert!(notice(&checks, 0).is_none() && notice(&imports, 0).is_none());
    }

    // Property: each kind of change is one sentence with both values, and one of a number that the page does not show is
    // none. Source of truth: the sentences written here from docs/spec/web.md#home.
    #[test]
    fn a_change_is_told_with_both_values() {
        let shown = |value: f64| json!({ "value": value, "as_of": "2027-06-02" });
        let sentence = |what: &str, name: Option<&str>, start: &str, before: f64, last: f64| {
            let change = json!({
                "what": what, "name": name, "start": start, "before": shown(before), "last": shown(last),
            });
            let told = told(
                &Context::default(),
                &serde_json::from_value(change).unwrap(),
            )?;
            Some(read(told.as_str()))
        };
        assert_eq!(
            sentence(
                "revised",
                Some("events_month"),
                "2027-04-01",
                55_300_000.0,
                56_000_000.0
            )
            .unwrap(),
            "The events of April 2027 rose from 55,300,000 to 56,000,000 after they were first counted."
        );
        assert_eq!(
            sentence(
                "revised",
                Some("authors_month"),
                "2027-04-01",
                423_004.0,
                401_000.0
            )
            .unwrap(),
            "The keys that signed an event in April 2027 fell from 423,004 to 401,000 after they were first counted."
        );
        assert_eq!(
            sentence("revised", Some("events_day"), "2027-05-31", 10.0, 12.0).unwrap(),
            "The events of 31 May 2027 rose from 10 to 12 after they were first counted."
        );
        assert_eq!(
            sentence("coverage_fell", None, "2027-05-01", 0.901, 0.7).unwrap(),
            "Fewer relays gave their events of May 2027: 70.0 % covered it, 90.1 % the month before."
        );
        assert_eq!(
            sentence("revised", Some("events_total"), "2027-05-31", 1.0, 2.0),
            None
        );
    }

    // Property: the changes of numbers that the page does not show take no place of the six: the coverage that fell, which
    // the summary lists behind them, is told. Source of truth: the order of `changes` for a month whose every headline moved
    // (docs/spec/api.md#res-stats-summary), and docs/spec/web.md#home.
    #[test]
    fn a_change_that_is_not_told_takes_no_place() {
        let shown = |value: f64| json!({ "value": value, "as_of": "2027-06-08" });
        let change = |what: &str, name: Option<&str>, start: &str| -> Change {
            serde_json::from_value(json!({
                "what": what, "name": name, "start": start, "before": shown(0.9), "last": shown(0.7),
            }))
            .unwrap()
        };
        let may = [
            "events_month",
            "authors_month",
            "authors_new_month",
            "authors_two_days_month",
            "authors_note_month",
            "relays_month",
            "relays_half",
            "relays_90",
        ];
        let mut changes: Vec<Change> = may
            .iter()
            .map(|name| change("revised", Some(name), "2027-05-01"))
            .collect();
        changes.push(change("coverage_fell", None, "2027-05-01"));
        changes.push(change("revised", Some("events_month"), "2027-04-01"));
        let context = Context::default();
        let told: Vec<String> = sentences(&context, changes.iter())
            .iter()
            .map(|told| read(told.as_str()))
            .collect();
        assert_eq!(told.len(), 4, "{told:?}");
        assert!(told[2].starts_with("Fewer relays gave their events of May 2027"));
        assert!(told[3].starts_with("The events of April 2027"));
        let many = std::iter::repeat_n(&changes[0], 9);
        assert_eq!(sentences(&context, many).len(), 6);
    }
}
