//! The home (docs/spec/web.md#home): the universal box, the headline numbers of the last complete month, the last
//! complete day, and the coverage of the month; before the first of them, what the installation has so far, from its
//! status. Each number is a field of one document; the page computes none.

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use bigbrotr_core::doc::{
    AuthorsDoc, CollectionRole, CoverageDoc, CoverageItems, Health, MonthRelays, Period,
    RelayCountsDoc, RelaysBy, RoleState, Seen, Sightings, StatusDoc,
};
use bigbrotr_core::time::{Axis, End, Time, created_day, parse};
use bigbrotr_core::unix_ms;
use bigbrotr_query::stats::{self, AuthorsAsk, Paging, Range, When};
use bigbrotr_query::{By, CoverageFilter, KindsSoFar, ReadError, RelayFilter};

use super::blocks::{Notice, Source};
use super::fmt::{self, To};
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::Page;
use super::state::{self, Lens};
use super::{chart, coverage, go};
use crate::http::params::Params;
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/";
const TITLE: &str = "The Nostr network as this installation sees it";
const DAY_MS: i64 = 86_400_000;
/// The largest kinds that the page names.
const KINDS: usize = 5;
/// The statistics of a day are there half an hour after it.
const JOB_MS: i64 = 30 * 60 * 1000;

pub(super) async fn home(
    visit: Visit,
    State(app): State<Arc<App>>,
    p: Params,
) -> Result<Html, Problem> {
    p.done()?;
    let (q, budget) = (visit.query(), visit.budget());
    let now_ms = unix_ms(std::time::SystemTime::now());
    let roles = q.collection().await?.roles;
    let collects = roles.contains(&CollectionRole::Collect);
    let collected = RelayFilter::default();
    let up = q.relay_counts(&collected, RelaysBy::Health, budget);
    let months = async {
        if !collects {
            return Ok(None);
        }
        let all = CoverageFilter::default();
        q.coverage(By::Month, &all, 3, None, budget).await.map(Some)
    };
    let (up, months) = visit.both(up, months).await;
    let mut known = Known {
        collects,
        only_imports: roles.is_empty(),
        up: there(up)?,
        coverage: months?,
        ..Known::default()
    };
    known.day = known
        .coverage
        .as_ref()
        .and_then(|doc| doc.complete_to.clone());
    known.month = known.day.as_deref().and_then(last_month);
    if let (Some(month), Some(day)) = (&known.month, &known.day) {
        let month = authors(&visit, Period::Month, month);
        let (month, day) = visit.both(month, authors(&visit, Period::Day, day)).await;
        (known.keys_month, known.keys_day) = (there(month)?, there(day)?);
    }
    if known.of_month().is_none() {
        // Before the first complete month: what is here so far. A status that cannot be read takes no page away.
        let (status, sightings) = tokio::join!(app.installation.status(), q.sightings());
        (known.status, known.sightings) = (status.ok(), Some(sightings));
        known.kinds = match q.largest_kinds(KINDS, budget).await {
            Ok(kinds) => Some(kinds),
            Err(ReadError::QueryTooBroad { .. }) => None,
            Err(e) => return Err(e.into()),
        };
    }
    Ok(Html::of(&HomePage::new(visit.page(TITLE), &known, now_ms)))
}

/// The document, or `None` for one that is not there yet; any other error is the answer of the page.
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

/// The keys that signed an event in one `period` that starts at `start`, a day or a month.
async fn authors(visit: &Visit, period: Period, start: &str) -> Result<AuthorsDoc, ReadError> {
    let when = When::parse(start).ok();
    let ask = AuthorsAsk {
        range: Range {
            since: when,
            until: when,
        },
        period: Some(period),
        compare: None,
        as_of: None,
    };
    let page = Paging {
        limit: 1,
        after: None,
    };
    stats::authors(visit.query(), &ask, page, visit.budget()).await
}

/// The last month whose every day is complete, with the last complete day `day`.
fn last_month(day: &str) -> Option<String> {
    let Ok(Time::At(last)) = parse(day, Axis::CreatedAt, End::Last) else {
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
    /// The last complete insert day.
    day: Option<String>,
    /// The last month whose every day is complete.
    month: Option<String>,
    coverage: Option<CoverageDoc>,
    keys_month: Option<AuthorsDoc>,
    keys_day: Option<AuthorsDoc>,
    /// All three only while there is no complete month.
    status: Option<StatusDoc>,
    sightings: Option<Sightings>,
    kinds: Option<KindsSoFar>,
}

impl Known {
    /// The coverage of the last complete month.
    fn of_month(&self) -> Option<&MonthRelays> {
        let month = self.month.as_deref()?;
        match &self.coverage.as_ref()?.items {
            CoverageItems::Months(items) => items.iter().find(|item| item.month == month),
            CoverageItems::Relays(_) => None,
        }
    }

    fn seen(&self) -> Option<&Seen> {
        self.status.as_ref()?.seen.as_ref()
    }

    /// No event is stored.
    fn is_empty(&self) -> bool {
        let has_kinds = self.kinds.as_ref().is_some_and(|k| !k.kinds.is_empty());
        self.of_month().is_none() && self.day.is_none() && self.seen().is_none() && !has_kinds
    }
}

/// A headline number.
struct Tile {
    label: Html,
    /// The page of the number, where this serve has it.
    href: Option<String>,
    value: Html,
    lines: Vec<Html>,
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

/// The coverage of the month, in its five parts.
struct Covered {
    month: String,
    covered: u64,
    collected: u64,
    meter: Html,
    parts: Vec<chart::Part>,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    page: Page,
    field: Html,
    tiles: Vec<Tile>,
    so_far: Option<SoFar>,
    /// The last complete day, and the keys that signed an event in it.
    day: Option<String>,
    keys_day: Option<Html>,
    covered: Option<Covered>,
    notice: Option<Html>,
    source: Html,
}

impl HomePage {
    fn new(base: Page, known: &Known, now_ms: i64) -> HomePage {
        let month = known.month.as_deref();
        let of_month = known.of_month();
        let keys = |doc: &Option<AuthorsDoc>| {
            let items = doc.as_ref()?.items.as_ref()?;
            Some(items.first()?.authors)
        };
        let context = &base.context;
        let first = match (of_month, known.status.as_ref(), known.seen()) {
            (Some(month), ..) => Some(events_tile(context, month)),
            (None, Some(status), Some(seen)) => {
                Some(stored_tile(context, status, seen, known.sightings.as_ref()))
            }
            _ => None,
        };
        let tiles = [
            first,
            month
                .zip(keys(&known.keys_month))
                .map(|(m, n)| keys_tile(context, m, n)),
            known
                .up
                .as_ref()
                .and_then(|doc| up_tile(context, doc, known.collects)),
        ];
        let as_of_ms = known.up.as_ref().map_or(now_ms, |doc| doc.as_of_ms);
        let mut json = vec!["/v1/relays/count?by=health".to_owned()];
        if known.status.is_some() && context.reader.is_ops() {
            json.push("/v1/status".to_owned());
        }
        if let (Some(month), Some(day)) = (month, &known.day) {
            json.push("/v1/coverage?by=month&limit=3".to_owned());
            for (period, start) in [("month", month), ("day", day)] {
                json.push(format!(
                    "/v1/stats/authors?period={period}&since={start}&until={start}"
                ));
            }
        }
        json.retain(|_| context.leads("/docs"));
        let views: &[&str] = if month.is_some() {
            &[
                "PostgreSQL: relays",
                "bb.coverage_month",
                "bb.active_authors",
            ]
        } else {
            &["PostgreSQL: relays, status rows", "bb.event"]
        };
        let so_far = of_month.is_none().then(|| so_far(context, known)).flatten();
        HomePage {
            page: Page {
                as_of_ms: Some(as_of_ms),
                json: json.clone(),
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
            field: go::field("", Some("Open an event, an author, a relay or a kind")),
            tiles: tiles.into_iter().flatten().collect(),
            so_far,
            day: known.day.clone(),
            keys_day: keys(&known.keys_day).map(fmt::number),
            covered: of_month.map(covered),
            notice: notice(known, now_ms),
            source: Source {
                json: json.into_iter().next(),
                ..Source::new(views, as_of_ms)
            }
            .into(),
        }
    }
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

/// The events that collect has written, with the one count of their sightings and how fast they come.
fn stored_tile(context: &Context, status: &StatusDoc, seen: &Seen, of: Option<&Sightings>) -> Tile {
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
        label: Html::text("Events stored"),
        href: context.to("/events", ""),
        value: fmt::number(seen.events),
        lines: [since(seen, status.as_of_ms)]
            .into_iter()
            .chain(on_relays)
            .chain(rate)
            .collect(),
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
            "{} of {} relays are done",
            fmt::count(relays.history_done.into()),
            fmt::count(relays.history.into())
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

fn events_tile(context: &Context, m: &MonthRelays) -> Tile {
    Tile {
        label: fmt::said(&format!("Events seen, {}", m.month)),
        href: context.to("/stats/events", "?period=month"),
        value: fmt::rounded(m.events),
        lines: Vec::new(),
    }
}

fn keys_tile(context: &Context, month: &str, keys: u64) -> Tile {
    Tile {
        label: fmt::said(&format!("Keys that signed an event, {month}")),
        href: context.to("/stats/authors", "?period=month"),
        value: fmt::number(keys),
        lines: Vec::new(),
    }
}

/// `None` while the census judges no relay, which is no zero: it is off or gone, or its first round has not ended.
fn up_tile(context: &Context, doc: &RelayCountsDoc, collects: bool) -> Option<Tile> {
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
    let total = if collects {
        #[derive(Template)]
        #[template(
            source = r#"of {{ fmt::number(total) }} collected{% if *addresses > 0 %} on {{ fmt::number(addresses) }} addresses{% if *cdn > 0 %} and {{ fmt::number(cdn) }} CDN addresses{% endif %}{% endif %}"#,
            ext = "html"
        )]
        struct Of<'a> {
            total: &'a u64,
            addresses: &'a u64,
            cdn: &'a u64,
        }
        Html::of(&Of {
            total: &doc.total,
            addresses: &doc.addresses,
            cdn: &doc.addresses_cdn,
        })
    } else {
        fmt::said(&format!(
            "of {} active relays that the census checks",
            fmt::count(doc.total)
        ))
    };
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(href) = href %}<a href="{{ href }}">{{ lens }} {{ fmt::number(down) }}</a>{% else %}{{ lens }} {{ fmt::number(down) }}{% endif %}{% if unknown != 0 %}&nbsp;· not checked yet, or not sure: {{ fmt::number(unknown) }}{% endif %}"#,
        ext = "html"
    )]
    struct Others {
        lens: Html,
        href: Option<String>,
        down: u64,
        unknown: u64,
    }
    Some(Tile {
        label: Html::text("Relays up, now"),
        href: context.to("/relays", "?health=up"),
        value: fmt::number(up),
        lines: vec![
            total,
            Html::of(&Others {
                lens: state::lens(Lens::Down, Health::Down.as_str()),
                href: context.to("/relays", "?health=down"),
                down,
                unknown,
            }),
        ],
    })
}

fn covered(m: &MonthRelays) -> Covered {
    let (meter, parts) = coverage::parts(m);
    Covered {
        month: m.month.clone(),
        covered: m.relays_covered,
        collected: m.relays_collected,
        meter,
        parts,
    }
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
    if known.day.is_some() {
        return None;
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
