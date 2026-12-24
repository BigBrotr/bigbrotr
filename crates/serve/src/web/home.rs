//! The home (docs/spec/web.md#home): the universal box, the headline numbers of the last complete month, the last
//! complete day, and the coverage of the month. Each number is a field of one document; the page computes none.

use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use bigbrotr_core::doc::{
    AuthorsDoc, CollectionRole, CoverageDoc, CoverageItems, Health, MonthRelays, Period,
    RelayCountsDoc, RelaysBy,
};
use bigbrotr_core::time::{Axis, End, Time, parse};
use bigbrotr_core::unix_ms;
use bigbrotr_query::stats::{self, AuthorsAsk, Paging, Range, When};
use bigbrotr_query::{By, CoverageFilter, ReadError, RelayFilter};

use super::blocks::{Notice, Source};
use super::fmt::{self, To};
use super::head::{Share, Visit};
use super::html::Html;
use super::page::Page;
use super::state::{self, Lens};
use super::{chart, coverage, go, status};
use crate::http::params::Params;
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/";
const TITLE: &str = "The Nostr network as this installation sees it";
const DAY_MS: i64 = 86_400_000;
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
    // One after the other: a request has one slot of its ClickHouse user.
    let up = q
        .relay_counts(&RelayFilter::default(), RelaysBy::Health, budget)
        .await;
    let mut known = Known {
        collects,
        only_imports: roles.is_empty(),
        up: there(up)?,
        ..Known::default()
    };
    if collects {
        let months = q
            .coverage(By::Month, &CoverageFilter::default(), 3, None, budget)
            .await?;
        known.day = months.complete_to.clone();
        let month = months.complete_to.as_deref().and_then(last_month);
        if let (Some(month), Some(day)) = (&month, &known.day) {
            known.keys_month = there(authors(&visit, Period::Month, month).await)?;
            known.keys_day = there(authors(&visit, Period::Day, day).await)?;
        }
        known.month = month;
        known.coverage = Some(months);
    }
    // Before the first complete day the operator reads how the start goes; before the first row of collect there is no
    // status, and the page answers without it.
    let mut start = None;
    if collects && known.day.is_none() && visit.context().reader.is_ops() {
        let doc = app.installation.status().await.ok();
        start = doc.map(|doc| status::first_screen(&app.installation.screen(&doc), &doc));
    }
    Ok(Html::of(&HomePage::new(
        visit.page(TITLE),
        &known,
        start,
        now_ms,
    )))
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
    let next = fmt::created_day(last.saturating_add(1));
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
}

/// A headline number.
struct Tile {
    label: Html,
    href: String,
    value: Html,
    lines: Vec<Html>,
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
    collects: bool,
    tiles: Vec<Tile>,
    /// The last complete day, and the keys that signed an event in it.
    day: Option<String>,
    keys_day: Option<Html>,
    covered: Option<Covered>,
    notice: Option<Html>,
    start: Option<Html>,
    source: Html,
}

impl HomePage {
    fn new(base: Page, known: &Known, start: Option<Html>, now_ms: i64) -> HomePage {
        let month = known.month.as_deref();
        let months = known.coverage.as_ref().map(|doc| &doc.items);
        let of_month = match (months, month) {
            (Some(CoverageItems::Months(items)), Some(month)) => {
                items.iter().find(|item| item.month == month)
            }
            _ => None,
        };
        let keys = |doc: &Option<AuthorsDoc>| {
            let items = doc.as_ref()?.items.as_ref()?;
            Some(items.first()?.authors)
        };
        let tiles = [
            of_month.map(events_tile),
            month
                .zip(keys(&known.keys_month))
                .map(|(m, n)| keys_tile(m, n)),
            known
                .up
                .as_ref()
                .and_then(|doc| up_tile(doc, known.collects)),
        ];
        let as_of_ms = known.up.as_ref().map_or(now_ms, |doc| doc.as_of_ms);
        let mut json = vec!["/v1/relays/counts?by=health".to_owned()];
        if let (Some(month), Some(day)) = (month, &known.day) {
            json.push("/v1/coverage?by=month&limit=3".to_owned());
            for (period, start) in [("month", month), ("day", day)] {
                json.push(format!(
                    "/v1/stats/authors?period={period}&since={start}&until={start}"
                ));
            }
        }
        let views: &[&str] = if month.is_some() {
            &[
                "PostgreSQL: relays",
                "bb.coverage_month",
                "bb.active_authors",
            ]
        } else {
            &["PostgreSQL: relays"]
        };
        HomePage {
            page: Page {
                as_of_ms: Some(as_of_ms),
                json: json.clone(),
                own_box: true,
                no_events: known.collects && known.day.is_none(),
                share: Some(Share {
                    path: PATH.to_owned(),
                    description: "How large and how alive the Nostr network is, as this \
                                  installation sees it."
                        .to_owned(),
                }),
                ..base
            },
            field: go::field("", Some("Open an event, an author, a relay or a kind")),
            collects: known.collects,
            tiles: tiles.into_iter().flatten().collect(),
            day: known.day.clone(),
            keys_day: keys(&known.keys_day).map(fmt::number),
            covered: of_month.map(covered),
            notice: notice(known, now_ms),
            start,
            source: Source {
                json: json.into_iter().next(),
                ..Source::new(views, as_of_ms)
            }
            .into(),
        }
    }
}

fn events_tile(m: &MonthRelays) -> Tile {
    Tile {
        label: fmt::said(&format!("Events seen, {}", m.month)),
        href: "/stats/events?period=month".to_owned(),
        value: fmt::rounded(m.events),
        lines: Vec::new(),
    }
}

fn keys_tile(month: &str, keys: u64) -> Tile {
    Tile {
        label: fmt::said(&format!("Keys that signed an event, {month}")),
        href: "/stats/authors?period=month".to_owned(),
        value: fmt::number(keys),
        lines: Vec::new(),
    }
}

/// `None` with the census off and before its first round: it has seen no relay, which is no zero.
fn up_tile(doc: &RelayCountsDoc, collects: bool) -> Option<Tile> {
    let of = |health: Health| {
        let word = health.as_str();
        let item = doc
            .items
            .iter()
            .find(|item| item.value.as_deref() == Some(word));
        item.map_or(0, |item| item.relays)
    };
    let (up, down) = (of(Health::Up), of(Health::Down));
    if up + down == 0 {
        return None;
    }
    let total = if collects {
        #[derive(Template)]
        #[template(
            source = r#"of {{ fmt::number(total) }} collected on {{ fmt::number(addresses) }} addresses{% if *cdn > 0 %} and {{ fmt::number(cdn) }} CDN addresses{% endif %}"#,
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
        source = r#"<a href="/relays?health=down">{{ lens }} {{ fmt::number(down) }}</a>"#,
        ext = "html"
    )]
    struct Down {
        lens: Html,
        down: u64,
    }
    Some(Tile {
        label: Html::text("Relays up, now"),
        href: "/relays?health=up".to_owned(),
        value: fmt::number(up),
        lines: vec![
            total,
            Html::of(&Down {
                lens: state::lens(Lens::Down, Health::Down.as_str()),
                down,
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
                "not collected: coverage, and every statistic of a complete insert day",
            )],
        ));
    }
    if !known.collects {
        return Some(note(
            "This installation checks relays and collects no events",
            vec![
                state::words(
                    Lens::Unknown,
                    "not collected: events, keys, coverage and every statistic of them",
                ),
                fmt::said(
                    "Every kind is skip in [collect]: a level for a kind starts collect, and the counts start at \
                     its first complete insert day.",
                ),
            ],
        ));
    }
    if known.day.is_some() {
        return None;
    }
    let (day, at) = first_day(now_ms);
    Some(note(
        "The overview appears after the first complete insert day",
        vec![fmt::said(&format!(
            "Expected {at} UTC: the statistics job closes the day {day} half an hour after midnight UTC. Until then no \
             number of the network is complete, so none is shown."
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
