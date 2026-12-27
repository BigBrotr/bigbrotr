//! The home (docs/spec/web.md#home): the universal box, the headline numbers with their change and their last periods, the
//! events of the last 30 days and the families of the month, and what changed; before the first complete month, what the
//! installation has so far, from its status. Each number is a field of one document; the page computes none.

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use bigbrotr_core::doc::{
    By, Change, CollectionRole, Headline, Health, MissingWord, Moved, Period, RelayCountsDoc,
    RelaysBy, RoleState, Seen, Sightings, StatsEventsDoc, StatsSummaryDoc, StatusDoc, SummaryItem,
};
use bigbrotr_core::time::{Axis as Along, Date, End, Time, created_day, parse};
use bigbrotr_core::unix_ms;
use bigbrotr_query::stats::{self, EventsAsk, GroupsAsk, Paging, Range, Sort, SummaryAsk, When};
use bigbrotr_query::{KindsSoFar, ReadError, RelayFilter};

use super::blocks::{Notice, Source, failed};
use super::chart::{self, Axis, Compared, Frame, Plot, Rank, Ranking, Tables, Value, Whole};
use super::fmt::{self, Reading, To};
use super::go;
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::Page;
use super::question;
use super::state::{self, Lens};
use crate::http::params::{self, Params};
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/";
const TITLE: &str = "The Nostr network as this installation sees it";
const DAY_MS: i64 = 86_400_000;
/// The largest kinds that the page names.
const KINDS: usize = 5;
/// The months of a small chart at most, and the days of the charts of days, the last closed one with them.
const MONTHS: i64 = 13;
const DAYS: i64 = 30;
/// The changes that the page tells; the summary has them all.
const CHANGES: usize = 6;
/// The statistics of a day are there half an hour after it.
const JOB_MS: i64 = 30 * 60 * 1000;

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
    let collected = RelayFilter::default();
    let up = q.relay_counts(&collected, RelaysBy::Health, budget);
    let months = async {
        let names = [Headline::EventsMonth, Headline::AuthorsMonth];
        match collects {
            true => there(headlines(&visit, &names, None).await),
            false => Ok(None),
        }
    };
    let (up, months) = visit.both(up, months).await;
    let mut known = Known {
        collects,
        only_imports: roles.is_empty(),
        months: months?,
        ..Known::default()
    };
    known.up = known.unless_failed("Relays up", up);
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
        known.days = known.unless_failed("The last 30 days", days);
        known.families = families.and_then(|read| known.unless_failed("Events by family", read));
    }
    if known.month().is_none() {
        // Before the first complete month: what is here so far. A status that cannot be read takes no page away.
        let (status, sightings) = tokio::join!(app.installation.status(), q.sightings());
        (known.status, known.sightings) = (status.ok(), Some(sightings));
        known.kinds = match q.largest_kinds(KINDS, budget).await {
            Err(ReadError::QueryTooBroad { .. }) => None,
            read => known.unless_failed("The largest kinds", read),
        };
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
    matches!(
        e,
        ReadError::NotFound { .. } | ReadError::NoStatistics { .. }
    )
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
            since: since.and_then(|day| u16::try_from(day).ok()).map(When::Day),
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
            since: when,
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
    /// No role asks a relay.
    only_imports: bool,
    up: Option<RelayCountsDoc>,
    /// The headline numbers of the last months, and of the last days; none before the first closed day.
    months: Option<StatsSummaryDoc>,
    days: Option<StatsSummaryDoc>,
    /// The events of the last complete month.
    families: Option<StatsEventsDoc>,
    /// All three only while there is no complete month.
    status: Option<StatusDoc>,
    sightings: Option<Sightings>,
    kinds: Option<KindsSoFar>,
    /// A notice for each block whose read failed.
    failed: Vec<Html>,
}

impl Known {
    /// The document of one block, or `None` for one that is not there: its notice says why where the read failed.
    fn unless_failed<T>(&mut self, of: &str, read: Result<T, ReadError>) -> Option<T> {
        match read {
            Ok(doc) => Some(doc),
            Err(e) => {
                self.failed.extend((!is_absent(&e)).then(|| failed(of, &e)));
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

    /// What the page shows as it was a day before, because the job of the last day has not counted it yet.
    fn to_come(&self) -> Vec<&'static str> {
        let docs = self.months.iter().chain(&self.days);
        let missing: Vec<&(String, MissingWord)> = docs.flat_map(|doc| &doc.missing.0).collect();
        let is_to_come = |name: Headline| {
            let word = missing.iter().find(|(path, _)| path == name.as_str());
            word.is_some_and(|(_, word)| *word == MissingWord::NotYet) && !self.of(name).is_empty()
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

    /// The events that the record has got, from relays and imports.
    fn stored(&self) -> Option<u64> {
        self.status.as_ref()?.stored
    }

    /// No event is stored.
    fn is_empty(&self) -> bool {
        let has_kinds = self.kinds.as_ref().is_some_and(|k| !k.kinds.is_empty());
        self.day().is_none() && self.stored().is_none() && !has_kinds
    }
}

/// A headline number: what it counts, its value, its change and its last periods.
struct Tile {
    label: Html,
    /// The page of the number, where this serve has it.
    href: Option<String>,
    value: Html,
    change: Option<Html>,
    chart: Option<Html>,
    lines: Vec<Html>,
}

impl Tile {
    fn of(label: Html, value: Html) -> Tile {
        Tile {
            label,
            href: None,
            value,
            change: None,
            chart: None,
            lines: Vec::new(),
        }
    }
}

/// What an installation with no complete month has so far.
struct SoFar {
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
    field: Html,
    tiles: Vec<Tile>,
    so_far: Option<SoFar>,
    /// The events of the last days.
    days: Option<Html>,
    /// The families of the month, and that month in words.
    families: Option<(Html, String)>,
    changes: Vec<String>,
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
        if let (Some(status), Some(stored)) = (known.status.as_ref(), known.stored()) {
            tiles.push(stored_tile(
                context,
                status,
                stored,
                known.sightings.as_ref(),
            ));
        }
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
        let mut json = vec!["/v1/relays/count?by=health".to_owned()];
        if known.status.is_some() && context.reader.is_ops() {
            json.push("/v1/status".to_owned());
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
        } else {
            &["PostgreSQL: relays, status rows", "bb.event"]
        };
        let is_first = known.month().is_none();
        let so_far = is_first.then(|| so_far(context, known)).flatten();
        let changes = known.months.iter().flat_map(|doc| &doc.changes);
        HomePage {
            field: go::field("", Some("Open an event, an author, a relay or a kind")),
            tiles,
            so_far,
            days: by_day.map(|chart| chart.figure),
            families,
            changes: sentences(changes),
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

/// What the numbers count, where the page has them.
fn method(known: &Known) -> Vec<Html> {
    let Some(day) = known.day() else {
        return Vec::new();
    };
    let to_come = match known.to_come() {
        none if none.is_empty() => String::new(),
        some => format!(" Not counted up to that day yet: {}.", some.join(", ")),
    };
    let lines = [
        format!("The numbers are counted once a day, and complete to {day}.{to_come}"),
        "Events seen: each event counts once, in the month or the day that its author wrote in it (created_at), however \
         many relays had it."
            .to_owned(),
        "Keys: a key with an event of the month, once. One person can hold many keys. The keys that sign one event, as \
         those of gift wraps do, are left out."
            .to_owned(),
        "A change is between two closed periods. “Low coverage” stands where fewer than 0.8 of the collected relays \
         gave the month, or where those that gave it have fewer than 0.8 of the events of the three months before: the \
         number can be low because this installation read less."
            .to_owned(),
    ];
    lines.iter().map(|line| fmt::said(line)).collect()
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
    let since = doc.params.since.as_deref();
    let since = since.map_or(String::new(), |since| format!("&since={since}"));
    format!("/v1/stats/summary?name={}{since}", names.join(","))
}

/// `November 2026`, from `2026-11`.
pub(super) fn month_said(month: &str) -> String {
    match Date::parse_day(&format!("{month}-01")) {
        Some(day) => {
            let (year, month, _) = fmt::civil(day.days());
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
    match item.coverage {
        Some(coverage) if coverage.low_coverage => Value::Low(item.last.value.0),
        _ => Value::Whole(item.last.value.0),
    }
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
    let is_low = |item: &SummaryItem| item.coverage.is_some_and(|of| of.low_coverage);
    let low = if is_low(last) { " (low coverage)" } else { "" };
    let count = fmt::whole(last.last.value.0);
    let change = last.compared.as_ref().map(|before| {
        let day = Date::parse_day(&before.start).map(|day| fmt::civil(day.days()));
        let month = day.map_or("", |(_, month, _)| fmt::month_name(month));
        let is_before = |item: &&&SummaryItem| item.start.as_ref() == Some(&before.start);
        let low_before = items
            .iter()
            .find(is_before)
            .is_some_and(|item| is_low(item));
        let has_changed = last.coverage_changed == Some(true);
        let reading = Reading::of((low_before, is_low(last)), has_changed);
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
            let family = item.group.family?.as_str();
            Some((family, link(family), item.numbers.events))
        })
        .collect();
    let rows: Vec<Rank<'_>> = named
        .iter()
        .map(|(name, link, value)| Rank {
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
        whole: Whole::Parts(rows.iter().map(|row| row.value).sum()),
        rows: 8,
        compared: Compared::Nothing,
    };
    Some(chart::ranked(&frame, &ranking, &rows).figure)
}

/// The first changes that the page has a sentence for: those of a number that it does not show take no place.
fn sentences<'a>(changes: impl Iterator<Item = &'a Change>) -> Vec<String> {
    changes.filter_map(told).take(CHANGES).collect()
}

/// A change behind the newest numbers in one sentence.
fn told(change: &Change) -> Option<String> {
    let day = Date::parse_day(&change.start)?;
    let (year, month, _) = fmt::civil(day.days());
    let month = fmt::month_said(year, month);
    let count = |value: f64| fmt::count(fmt::whole(value));
    let (before, last) = (change.before.value.0, change.last.value.0);
    let what = match (change.what, change.name) {
        (Moved::CoverageFell, _) => {
            return Some(format!(
                "Fewer relays gave their events of {month}: {:.1} % covered it, {:.1} % the month before.",
                last * 100.0,
                before * 100.0
            ));
        }
        (Moved::Revised, Some(Headline::EventsMonth)) => format!("events of {month}"),
        (Moved::Revised, Some(Headline::AuthorsMonth)) => {
            format!("keys that signed an event in {month}")
        }
        (Moved::Revised, Some(Headline::EventsDay)) => {
            format!("events of {}", fmt::day_said(day.days()))
        }
        // the page has no such number
        (Moved::Revised, _) => return None,
    };
    let verb = if last > before { "rose" } else { "fell" };
    Some(format!(
        "The {what} {verb} from {} to {} after they were first counted.",
        count(before),
        count(last)
    ))
}

/// The line under a number that is not of the network yet.
fn since(seen: &Seen, as_of_ms: i64) -> Html {
    #[derive(Template)]
    #[template(source = "so far, since {{ at }}", ext = "html")]
    struct Since {
        at: Html,
    }
    let is_today = fmt::day_of(seen.since_ms) == fmt::day_of(as_of_ms);
    let at = match is_today {
        true => fmt::said(&format!("{} UTC", fmt::clock(seen.since_ms, To::Minute))),
        false => fmt::instant(seen.since_ms, To::Minute),
    };
    Html::of(&Since { at })
}

/// The events that the record has got, with the one count of their sightings and how fast they come.
fn stored_tile(context: &Context, status: &StatusDoc, stored: u64, of: Option<&Sightings>) -> Tile {
    let collect = status.roles.collect.as_ref();
    let rate = collect
        .filter(|collect| collect.state == RoleState::Running)
        .map(|collect| {
            let rate = collect.ingest.events_per_s;
            fmt::said(&format!("{rate:.1} new events a second now"))
        });
    let on_relays = of.and_then(|of| {
        let until = of.as_of.as_deref().map(|day| format!(" up to {day}"));
        let until = until.unwrap_or_default();
        let count = fmt::count(of.count?);
        Some(fmt::said(&format!("on relays: {count} sightings{until}")))
    });
    Tile {
        href: context.to("/events", ""),
        lines: status
            .seen
            .iter()
            .map(|seen| since(seen, status.as_of_ms))
            .chain(on_relays)
            .chain(rate)
            .collect(),
        ..Tile::of(Html::text("Events stored"), fmt::number(stored))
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
    let history = history.filter(|relays| relays.history > 0).map(|relays| {
        format!(
            "{} of {} {} done",
            fmt::count(relays.history_done.into()),
            fmt::counted(relays.history, "relay"),
            if relays.history == 1 { "is" } else { "are" }
        )
    });
    let as_of_ms = status.map_or(0, |status| status.as_of_ms);
    (!kinds.is_empty() || seen.is_some()).then(|| SoFar {
        since: seen.map(|seen| since(seen, as_of_ms)),
        is_about: found.is_some_and(|found| found.is_about),
        kinds,
        history,
    })
}

/// `None` while the census judges no relay, which is no zero: it is off or gone, or its first round has not ended.
fn up_tile(context: &Context, doc: &RelayCountsDoc) -> Option<Tile> {
    let of = |health: Health| {
        let word = health.as_str();
        let item = doc
            .items
            .iter()
            .find(|item| item.value.as_deref() == Some(word));
        item.map_or(0, |item| item.relays)
    };
    let (up, down, unknown) = (of(Health::Up), of(Health::Down), of(Health::Unknown));
    if up + down == 0 {
        return None;
    }
    let words = format!(
        "of {}, {} down{}",
        fmt::count(doc.total),
        fmt::count(down),
        match unknown {
            0 => String::new(),
            n => format!(", {} not checked yet or not sure", fmt::count(n)),
        }
    );
    Some(Tile {
        href: context.to("/relays", "?health=up"),
        lines: vec![fmt::said(&words)],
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
    if known.only_imports {
        return Some(note(
            "This installation holds imported data and asks no relay",
            vec![state::words(
                Lens::Unknown,
                "not collected: relays, coverage and every number of the network",
            )],
        ));
    }
    if !known.collects {
        return Some(note(
            "This installation checks relays and collects no events",
            vec![
                state::words(
                    Lens::Unknown,
                    "not collected: events, keys, coverage and every number of them",
                ),
                fmt::said(
                    "Every kind is skip in [collect] of its configuration. With a level for a kind it collects.",
                ),
            ],
        ));
    }
    if let Some(day) = known.day() {
        return question::behind(day, now_ms);
    }
    let (_, at) = first_day(now_ms);
    if known.is_empty() {
        return Some(note(
            "No event is stored yet",
            vec![Html::text(
                "The first events usually arrive within seconds of the first connection to a relay. Load this page \
                 again in a minute.",
            )],
        ));
    }
    Some(note(
        "No day is counted here yet",
        vec![fmt::said(&format!(
            "The numbers on this page are what this installation has so far, not yet numbers of the network. A day is \
             counted after midnight UTC: come back at {at} UTC."
        ))],
    ))
}

/// The day that ends next, and the time at which its statistics are there.
fn first_day(now_ms: i64) -> (String, String) {
    let day = now_ms.saturating_sub(JOB_MS).div_euclid(DAY_MS);
    let ready = day
        .saturating_add(1)
        .saturating_mul(DAY_MS)
        .saturating_add(JOB_MS);
    (fmt::day(day), fmt::moment(ready, To::Minute))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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

    // Property: with no collect the notice says which of the two it is: an installation that checks relays, or one that
    // asks none and holds imported data. Source of truth: docs/spec/web.md#states ("Monitor only", "Import only").
    #[test]
    fn what_an_installation_with_no_collect_is() {
        let of = |only_imports| {
            let known = Known {
                only_imports,
                ..Known::default()
            };
            notice(&known, 0).unwrap().as_str().to_owned()
        };
        let (checks, imports) = (of(false), of(true));
        assert!(checks.contains("This installation checks relays and collects no events"));
        assert!(imports.contains("This installation holds imported data and asks no relay"));
        assert!(
            !imports.contains("checks relays") && !imports.contains("skip"),
            "{imports}"
        );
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
            told(&serde_json::from_value(change).unwrap())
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
        let told = sentences(changes.iter());
        assert_eq!(told.len(), 4, "{told:?}");
        assert!(told[2].starts_with("Fewer relays gave their events of May 2027"));
        assert!(told[3].starts_with("The events of April 2027"));
        let many = std::iter::repeat_n(&changes[0], 9);
        assert_eq!(sentences(many).len(), 6);
    }

    // Property: the overview is expected at the first half hour after a midnight that is still to come. Source of truth:
    // by hand (2027-01-02 is day 20,820 since 1970).
    #[test]
    fn the_first_day_ends_at_midnight() {
        let midnight = 20_820 * DAY_MS;
        let of = |ms: i64| {
            let (day, at) = first_day(midnight + ms);
            (day, at)
        };
        let next = ("2027-01-02".to_owned(), "2027-01-03 00:30".to_owned());
        assert_eq!(of(JOB_MS), next);
        assert_eq!(of(DAY_MS - 1), next);
        let same = ("2027-01-01".to_owned(), "2027-01-02 00:30".to_owned());
        assert_eq!(of(JOB_MS - 1), same);
    }
}
