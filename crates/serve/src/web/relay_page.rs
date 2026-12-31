//! The page of one relay (docs/spec/web.md#relay), for two readers: a person who chooses a relay, and the operator of
//! it. The summary answers first; the tabs `view=` give the checks, the record, the sessions and the NIP-11 document.

use std::collections::BTreeMap;
use std::sync::Arc;

use askama::Template;
use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Response};
use bigbrotr_core::doc::{
    CollectionRole, DayEvents, Health, HealthDay, MissingWord, Received, RelayAlert, RelayDoc,
    RelayState, SeenOnNoOther, StatsRelayDoc,
};
use bigbrotr_core::relay_state::NotAsked;
use bigbrotr_core::time::Date;
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{relay_lines, shell_word};
use bigbrotr_query::stats::{self, Range, RelayAsk, Since, When};
use bigbrotr_query::{ReadError, missing};
use serde::Deserialize;

use super::address::Address;
use super::blocks::{Answer, Source, Title, or_unread};
use super::chart::{self, Axis, Chart, Frame, Plot, Tables, Value};
use super::go_on::{self, Go};
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::relay_cells as cells;
use super::relay_facts::{self, Fact};
use super::{about, events, fmt, go, question, relay, relay_tabs, state};
use crate::http::api::now_ms;
use crate::http::params::{self, Params};
use crate::http::{App, Problem, Relay, link};

pub(super) const PATH: &str = "/relays/{relay}";
/// The formats of the two documents of the summary.
pub(super) const RELAY: &str = "bigbrotr.relay/1";
pub(super) const STATS: &str = "bigbrotr.stats.relay/1";
/// The aliases that the line under the title names; the document has them all.
const ALIASES: usize = 6;
/// The closed UTC days of the charts.
const DAYS: usize = 30;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Tab {
    #[default]
    Summary,
    Checks,
    Collection,
    Sessions,
    Docs,
}

impl Tab {
    const ALL: [(Tab, &'static str, &'static str); 5] = [
        (Tab::Summary, "", "Summary"),
        (Tab::Checks, "checks", "Checks"),
        (Tab::Collection, "collection", "Collection"),
        (Tab::Sessions, "sessions", "Sessions"),
        (Tab::Docs, "docs", "Documents"),
    ];

    /// What the tab reads beside the document of the relay.
    fn reads(self) -> &'static str {
        match self {
            Tab::Summary => "The statistics of 30 days",
            Tab::Checks => "Its checks",
            Tab::Collection => "The events of this relay",
            Tab::Sessions => "Its sessions",
            Tab::Docs => "Its NIP-11 documents",
        }
    }
}

/// What a tab has of its own: its blocks, and what they give to the frame of the page.
#[derive(Default)]
pub(super) struct Part {
    pub body: Html,
    pub numbers: Vec<Html>,
    pub method: Vec<Html>,
    pub sources: Vec<Source>,
}

/// The relay that a page is of, as the parts of the page need it.
pub(super) struct Of<'a> {
    pub url: &'a RelayUrl,
    pub visit: &'a Visit,
    /// The request, for the links of a list.
    pub address: &'a Address,
    pub now_ms: i64,
    /// Why no event of the relay is counted: `NOT_COLLECTED` until its document is read.
    pub not_collected: &'a str,
}

impl Of<'_> {
    /// Why a block of the relay has no data here.
    pub(super) fn why(&self, word: MissingWord) -> missing::Reason {
        let text = match word {
            MissingWord::NotCollected => self.not_collected,
            MissingWord::NotMeasured => "no census round checks this relay from here",
            MissingWord::NotRecorded => {
                "this installation did not store in these days which relays had an event"
            }
            MissingWord::NotYet => "the next daily count adds them",
            MissingWord::Failed => "the last count failed, and it is tried again",
            _ => "the document of the relay has no value of them",
        };
        missing::Reason {
            text: text.to_owned(),
            fix: None,
        }
    }

    pub(super) fn path(&self) -> String {
        link("/relays", self.url, None)
    }

    /// The document `sub` of the relay, or the relay itself.
    pub(super) fn document(&self, sub: Option<&str>) -> String {
        link("/v1/relays", self.url, sub)
    }

    pub(super) fn stats(&self) -> String {
        link("/v1/stats/relays", self.url, None)
    }

    /// The source line of a document of the relay.
    pub(super) fn source(&self, format: &str, as_of_ms: i64, json: String) -> Source {
        Source {
            json: self.visit.context().json(json),
            ..Source::new(&[format], as_of_ms)
        }
    }
}

pub(super) async fn relay(
    visit: Visit,
    State(app): State<Arc<App>>,
    Relay(url): Relay,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Response, Problem> {
    p.one("tables", params::word::<String>);
    let tab: Tab = p.one("view", params::word).unwrap_or_default();
    let list = relay_tabs::List::of(tab, &mut p);
    p.done()?;
    let address = Address::of(&params::pairs(query.as_deref().unwrap_or_default())?);
    let now_ms = now_ms();
    let of = Of {
        url: &url,
        visit: &visit,
        address: &address,
        now_ms,
        not_collected: NOT_COLLECTED,
    };
    let (q, budget) = (visit.query(), visit.budget());
    let read = relay_tabs::read(tab, &of, &list);
    let (doc, read) = visit.both(q.relay(&url, budget), read).await;
    let doc = match doc {
        Ok(doc) => doc,
        Err(e) => return go::no_relay(&visit, &e).ok_or_else(|| e.into()),
    };
    let base = page(visit.page(format!("{} · relay", url.host())), &url, &doc);
    if doc.state == RelayState::Alias {
        return Ok(Html::of(&AliasPage::new(base, &of, &doc)).into_response());
    }
    let compared = go_on::with(super::compare::PATH, "r", url.as_str());
    let base = base.going_on(&[
        Go::Thing(
            super::compare::PATH,
            compared,
            "Compare it with another relay",
        ),
        Go::Of("overlap", "relay", url.as_str().to_owned()),
    ]);
    let read = or_unread(tab.reads(), read)?;
    let not_collected = not_collected(&visit, &doc).await;
    let of = Of {
        not_collected: &not_collected,
        ..of
    };
    let stats = match &read {
        Ok(relay_tabs::Read::Summary(stats)) => stats.as_deref(),
        _ => None,
    };
    let (part, answer) = match (&read, tab) {
        // the summary has more than its statistics
        (_, Tab::Summary) => (summary(&of, &app, &doc, stats), answer(&doc, stats)),
        (Ok(read), _) => (relay_tabs::part(&of, &doc, read, &list), None),
        (Err(_), _) => (Part::default(), None),
    };
    let mut sources = vec![of.source(RELAY, doc.as_of_ms, of.document(None))];
    sources.extend(part.sources);
    Ok(Html::of(&RelayPage {
        title: Title {
            kind: "Relay".to_owned(),
            id: Some(relay::title(&doc.url)),
            facts: head(visit.context(), &doc, now_ms),
            ..Title::default()
        }
        .into(),
        lines: lines(&doc, now_ms),
        answer,
        tabs: tabs(&of, tab),
        unread: read.as_ref().err().map(|unread| unread.notice.clone()),
        body: part.body,
        page: Page {
            as_of_ms: Some(doc.as_of_ms),
            share: base.share.map(|share| Share {
                description: description(&doc, stats),
                ..share
            }),
            tables,
            numbers: part.numbers,
            method: part.method,
            sources,
            ..base
        },
    })
    .into_response())
}

/// The statistics of a relay that the summary reads: of the last 30 days, so that they do not count the overlap of every
/// month. The reach has a window of its own.
pub(super) async fn of_30_days(of: &Of<'_>) -> Result<Option<StatsRelayDoc>, ReadError> {
    let since = When::parse(&since_30_days(of.now_ms));
    let since = since.map_or(Since::Recent, Since::At);
    statistics(of, Range { since, until: None }).await
}

/// The statistics of a relay in `range`; `None` before the first closed day, when no table of them has a row.
pub(super) async fn statistics(
    of: &Of<'_>,
    range: Range,
) -> Result<Option<StatsRelayDoc>, ReadError> {
    let ask = RelayAsk {
        url: of.url.clone(),
        range,
        as_of: None,
    };
    match stats::relay(of.visit.query(), &ask, of.visit.budget()).await {
        Err(ReadError::NoStatistics { .. }) => Ok(None),
        doc => doc.map(Some),
    }
}

pub(super) fn since_30_days(now_ms: i64) -> String {
    fmt::day_of(now_ms - 30 * fmt::DAY_MS)
}

/// The frame of every page of a relay. The address of a relay with a secret path is no page to share.
fn page(base: Page, url: &RelayUrl, doc: &RelayDoc) -> Page {
    let share = (!url.secret_path()).then(|| Share {
        path: link("/relays", url, None),
        description: String::new(),
    });
    Page {
        place: Some(Place::Relays),
        share,
        cli: Some(format!("bigbrotr relay show {}", shell_word(&doc.url))),
        ..base
    }
}

fn tabs(of: &Of<'_>, tab: Tab) -> Vec<(&'static str, String, bool)> {
    let path = of.path();
    let link = |(of, view, name): &(Tab, &str, &'static str)| {
        let href = if view.is_empty() {
            path.clone()
        } else {
            format!("{path}?view={view}")
        };
        (*name, href, *of == tab)
    };
    Tab::ALL.iter().map(link).collect()
}

/// The page of an address that is another name of a relay.
#[derive(Template)]
#[template(path = "relay-alias.html")]
struct AliasPage {
    page: Page,
    title: Html,
    relay: Option<Html>,
    since: Option<String>,
}

impl AliasPage {
    fn new(base: Page, of: &Of<'_>, doc: &RelayDoc) -> AliasPage {
        let target = doc.alias_of.as_deref();
        AliasPage {
            title: Title {
                kind: "Relay".to_owned(),
                id: Some(relay::title(&doc.url)),
                ..Title::default()
            }
            .into(),
            relay: target.map(|target| relay::link(of.visit.context(), target)),
            since: doc.alias_at_ms.map(fmt::day_of),
            page: Page {
                as_of_ms: Some(doc.as_of_ms),
                // the relay has the page of what is known of it
                share: None,
                sources: vec![of.source(RELAY, doc.as_of_ms, of.document(None))],
                ..base
            },
        }
    }
}

#[derive(Template)]
#[template(path = "relay.html")]
struct RelayPage {
    page: Page,
    title: Html,
    /// What a reader must know before the numbers: a relay that is down, that refuses, an alert.
    lines: Vec<Html>,
    answer: Option<Html>,
    tabs: Vec<(&'static str, String, bool)>,
    /// In the place of what the tab reads.
    unread: Option<Html>,
    body: Html,
}

/// The facts of the title line.
fn head(context: &Context, doc: &RelayDoc, now_ms: i64) -> Vec<Html> {
    // With no health nothing measures the relay.
    let is_checked = doc.health.is_some();
    // A relay that a user took back is dormant with no failed check.
    let is_down = doc.down_since_ms.is_some() || doc.state_reason.starts_with("down");
    let mut facts = vec![Html::text(match doc.state {
        RelayState::Active => "active",
        RelayState::Dormant if doc.state_reason.starts_with("refused") => match is_checked {
            true => "dormant (refused), checked once a day",
            false => "dormant (refused)",
        },
        RelayState::Dormant if !is_down => "dormant",
        RelayState::Dormant => match is_checked {
            true => "dormant (down), checked once a day",
            false => "dormant (down)",
        },
        RelayState::Alias => "alias",
        RelayState::Blocked => "blocked by the operator of this installation",
    })];
    let health = relay_facts::health(doc);
    facts.push(health.unwrap_or_else(|| {
        state::unknown(&format!("health {}", MissingWord::NotMeasured.label()))
    }));
    facts.extend(relay_facts::waits(doc));
    facts.push(Html::text(doc.network.as_str()));
    let collected = if doc.collected {
        "collected"
    } else {
        "not collected"
    };
    facts.push(Html::text(collected));
    let since = fmt::day_of(doc.discovered.at_ms);
    facts.push(fmt::said(&format!("known since {since}")));
    if !doc.aliases.is_empty() {
        let mut names = vec![Html::text("aliases ")];
        for (i, alias) in doc.aliases.iter().take(ALIASES).enumerate() {
            names.push(Html::text(if i == 0 { "" } else { ", " }));
            names.push(relay::link(context, alias));
        }
        let more = doc.aliases.len().saturating_sub(ALIASES);
        if more > 0 {
            names.push(fmt::said(&format!(" and {more} more")));
        }
        facts.push(cells::joined(&names));
    }
    if let Some(twin) = &doc.twin {
        let twin = relay::link(context, twin);
        facts.push(cells::with("same host also as {}", twin));
    }
    if let (Some(failing), Some(Health::Up)) = (&doc.failing, doc.health) {
        facts.push(cells::failing(failing, now_ms));
    }
    facts
}

/// The sentences under the title: each is there only while it is true.
fn lines(doc: &RelayDoc, now_ms: i64) -> Vec<Html> {
    let mut lines = Vec::new();
    let is_active = doc.state == RelayState::Active;
    if let Some(since) = doc
        .down_since_ms
        .filter(|_| is_active || doc.state == RelayState::Dormant)
    {
        let since = cells::time_of(since, now_ms);
        let others = doc.seen_up_by.map(|n| {
            let monitors = if n == 1 {
                "monitor sees"
            } else {
                "monitors see"
            };
            format!(" {} other {monitors} it up in 24 h.", fmt::count(n))
        });
        let others = others.unwrap_or_default();
        lines.push(format!("It does not answer since {since}.{others}"));
    }
    let form = cells::lines();
    lines.extend(relay_lines::limited(&doc.limited, &form).map(|line| format!("Limited: {line}.")));
    lines.extend(
        doc.pace
            .as_ref()
            .and_then(|pace| relay_lines::pace(pace, &form)),
    );
    let mut lines: Vec<Html> = lines.iter().map(|line| fmt::said(line)).collect();
    lines.extend(doc.alerts.iter().map(alert));
    lines
}

/// The alert `ListedRelayDown since 2026-12-08 14:05 UTC: …`, with no time where nobody knows its start.
fn alert(alert: &RelayAlert) -> Html {
    let since = alert.since_ms.map(|at| fmt::moment(at, fmt::To::Minute));
    let since = since.map_or_else(String::new, |at| format!(" since {at} UTC"));
    fmt::said(&format!(
        "Alert {}{since}: {}",
        fmt::visible(&alert.name),
        cells::cut(&fmt::visible(&alert.value), 200)
    ))
}

/// Does it answer, and how fast from here; a relay that nothing measured has no answer.
fn answer(doc: &RelayDoc, stats: Option<&StatsRelayDoc>) -> Option<Html> {
    let reach = stats.and_then(|stats| stats.reach.as_ref());
    let measured = reach.and_then(|reach| Some((reach.reachable_share?, reach)));
    let (value, words) = if let Some((share, reach)) = measured {
        let hours = cells::hours(reach.reachable_s.saturating_add(reach.unreachable_s));
        let days = fmt::counted(reach.days, "day");
        let words = format!("reachable, of {{}} measured in {days}");
        (fmt::share(share), cells::with(&words, hours))
    } else if let Some(rounds) = cells::rounds(&doc.open_success) {
        let words = match cells::left_out(&doc.open_success) {
            Some(left_out) => format!("answered in 7 days; left out: {left_out}"),
            None => "answered in 7 days".to_owned(),
        };
        (rounds, fmt::said(&words))
    } else {
        // the first hours: no round of it is judged yet
        let health = doc.health.filter(|health| *health != Health::Unknown)?;
        let at = fmt::moment(doc.latest.open.as_ref()?.at_ms, fmt::To::Minute);
        let words = format!("at the last check, {at} UTC");
        (cells::health(health, None), fmt::said(&words))
    };
    let path = cells::path_of(doc.network, relay_facts::cdn(doc));
    let open = doc.latency.open_p50_ms.map(|ms| {
        let words = match path {
            Some("edge") => "to open at the edge of its CDN, median of 24 h".to_owned(),
            Some(path) => format!("to open through {path}, median of 24 h"),
            None => "to open, median of 24 h".to_owned(),
        };
        (cells::latency(ms), words)
    });
    let events = doc.collection.as_ref().and_then(|c| c.events_30d);
    let events = events.map(|n| {
        let words = format!("{} seen in 30 days", fmt::things(n, "event"));
        (fmt::rounded(n), words)
    });
    let answer = Answer {
        value: value.into(),
        words,
        also: open.into_iter().chain(events).collect(),
        ..Answer::default()
    };
    Some(answer.into())
}

/// The sentence that another site shows: words, counts and dates only (docs/spec/web.md#share).
fn description(doc: &RelayDoc, stats: Option<&StatsRelayDoc>) -> String {
    let health = match doc.health {
        Some(Health::Up) => "up",
        Some(Health::Down) => "down",
        Some(Health::Unknown) => "health unknown",
        None => "health not measured",
    };
    let mut parts = vec![health.to_owned()];
    let reach = stats.and_then(|stats| stats.reach.as_ref());
    if let Some((reach, share)) = reach.and_then(|r| Some((r, r.reachable_share?))) {
        let hours = (reach.reachable_s.saturating_add(reach.unreachable_s) + 1_800) / 3_600;
        parts.push(format!(
            "reachable {} % of {} h measured in {}",
            fmt::percent(share).unwrap_or_default(),
            fmt::count(hours),
            fmt::counted(reach.days, "day")
        ));
    }
    if let Some(events) = doc.collection.as_ref().and_then(|c| c.events_30d) {
        parts.push(format!("{} seen in 30 days", fmt::counted(events, "event")));
    }
    let as_of = fmt::day_of(doc.as_of_ms);
    format!("{}. As of {as_of}.", parts.join(" · "))
}

/// The rows of a group of the fact sheet.
struct Group {
    name: &'static str,
    rows: Vec<(String, Html)>,
}

/// The groups that have something to say, in the order of the facts.
fn groups(facts: Vec<Fact>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for fact in facts {
        let Some(value) = fact.value else { continue };
        let row = (fact.name, value);
        match groups.last_mut().filter(|group| group.name == fact.group) {
            Some(group) => group.rows.push(row),
            None => groups.push(Group {
                name: fact.group,
                rows: vec![row],
            }),
        }
    }
    groups
}

#[derive(Template)]
#[template(path = "relay-summary.html")]
struct Summary<'a> {
    groups: Vec<Group>,
    /// The row of the relay on the page of the reach, where it has one.
    reach: Option<String>,
    vantage: Option<String>,
    no_other: Option<NoOther>,
    /// The health of the closed days, or why there is none.
    health: Html,
    /// The last closed day of the health.
    health_to: String,
    events: Html,
    events_to: Option<String>,
    /// The list of the events of these days.
    events_list: Option<String>,
    operator: Operator<'a>,
}

/// What the relay gave before the first closed day, which counts each event once.
#[derive(Template)]
#[template(path = "relay-so-far.html")]
struct SoFar(Received);

/// The events of the last complete month that no other relay here has.
struct NoOther {
    month: String,
    share: Html,
    events: Html,
    among: Option<u64>,
    is_low: bool,
    /// The author declares the relay, does not, and no stored list tells.
    declared: [Html; 3],
    /// Old enough that other relays may have dropped the events first.
    is_old: bool,
}

impl NoOther {
    fn new(o: &SeenOnNoOther, now_ms: i64) -> NoOther {
        let d = &o.declared;
        let end = o.month.split_once('-').and_then(|(year, month)| {
            let (year, month): (i64, i64) = (year.parse().ok()?, month.parse().ok()?);
            // the first day of the month after
            Some(fmt::first_day(year + month / 12, month % 12 + 1))
        });
        NoOther {
            month: o.month.clone(),
            share: fmt::share(o.share),
            events: fmt::number(o.events),
            among: o.relays_covered,
            is_low: question::is_low(o.low_coverage),
            declared: [d.yes, d.no, d.unknown].map(fmt::number),
            is_old: end.is_some_and(|end| now_ms / fmt::DAY_MS - end > 30),
        }
    }
}

fn summary(of: &Of<'_>, app: &App, doc: &RelayDoc, stats: Option<&StatsRelayDoc>) -> Part {
    let collection = doc.collection.as_ref();
    let month = month_of(doc);
    let last = of.now_ms.div_euclid(fmt::DAY_MS) - 1;
    let days = collection.and_then(|c| Some((c.days.as_deref()?, c.complete_to.as_deref()?)));
    let events = match days {
        Some((days, to)) => events_of_days(days, to),
        None => match state::word("collection.days", &doc.missing) {
            None | Some(MissingWord::NotYet | MissingWord::Failed) => {
                words(Html::of(&SoFar(doc.received)))
            }
            Some(word) => words(state::block(
                Some("The events of this relay"),
                word,
                &of.why(word),
            )),
        },
    };
    let health = health(of, doc, last);
    let agent = app.installation.user_agent();
    let contact = app.installation.about.contact.as_deref();
    let html = Html::of(&Summary {
        groups: groups(relay_facts::facts(doc, stats, month)),
        reach: stats
            .filter(|stats| stats.reach.is_some())
            .and_then(|_| question::reach_of(of.visit.context(), of.url)),
        vantage: cells::vantage(&doc.latency.vantage),
        no_other: collection
            .and_then(|c| c.seen_on_no_other.as_ref())
            .map(|o| NoOther::new(o, of.now_ms)),
        health: health.figure,
        health_to: fmt::day(last),
        events: events.figure,
        events_to: days.map(|(_, to)| to.to_owned()),
        events_list: days.and_then(|(days, _)| {
            // the document writes a secret path in its cut form
            let list = Address(vec![
                ("relay".to_owned(), of.url.as_str().to_owned()),
                ("since".to_owned(), days.first()?.day.clone()),
            ]);
            Some(list.to(events::PATH, &[], &[]))
        }),
        operator: Operator::new(doc, agent, contact),
    });
    let json = format!("{}?since={}", of.stats(), since_30_days(of.now_ms));
    Part {
        body: html,
        numbers: vec![health.numbers, events.numbers],
        method: METHOD.iter().map(|line| fmt::said(line)).collect(),
        // before the first closed day the document is a refusal
        sources: stats
            .map(|_| of.source(STATS, doc.as_of_ms, json))
            .into_iter()
            .collect(),
    }
}

/// How the numbers of the summary are counted.
const METHOD: [&str; 4] = [
    "Reachable: the reachable time over the time with a result, from the census rounds and the live socket, in the last \
     30 closed days. The hours with no result are unknown, and are in neither part.",
    "Open: from the TCP connect to the open WebSocket, without the DNS. Read: from the request to the first answer. A \
     time compares only inside one network, and from one host.",
    "Events seen: the events that this installation saw on the relay, by their own date. It says nothing of what the \
     relay has and never gave.",
    "On no other relay: the events of the month that no other collected relay gave to this installation, among the \
     relays that covered the month.",
];

/// The month of the shares over a month: one for all of them.
pub(super) fn month_of(doc: &RelayDoc) -> Option<&str> {
    let collection = doc.collection.as_ref()?;
    let no_other = collection.seen_on_no_other.as_ref().map(|o| &o.month);
    let month = no_other.or_else(|| Some(&collection.removals.as_ref()?.month));
    month.map(String::as_str)
}

/// Why no event of a relay is counted, where nothing says more.
pub(super) const NOT_COLLECTED: &str = "this installation does not collect from the relay now";

/// The one cause why no event of the relay is counted. Of a relay that is collected it is that the statistics, which read
/// the registry of the record, are behind the one of PostgreSQL; a block that counts one kind knows whether it is skipped.
async fn not_collected(visit: &Visit, doc: &RelayDoc) -> String {
    if doc.collected {
        return "the statistics do not know yet that this installation collects from the relay"
            .to_owned();
    }
    // with no answer of PostgreSQL the relay has its own cause, but for the list
    let here = visit.query().collection().await.ok();
    if let Some(here) = &here
        && !here.roles.contains(&CollectionRole::Collect)
    {
        return missing::reason(MissingWord::NotCollected, missing::Part::Record, here).text;
    }
    let cause = match (doc.state, doc.not_asked) {
        (RelayState::Alias, _) => "the address is another name of a relay",
        (RelayState::Blocked, _) => "the operator of this installation blocked the relay",
        (_, Some(word @ NotAsked::NetworkOff)) => word.says(doc.network),
        (_, Some(NotAsked::Imported)) => {
            "an import brought the relay, and no check has said that it answers"
        }
        (RelayState::Dormant, None) => {
            "the relay is dormant, and this installation collects from active relays alone"
        }
        (RelayState::Active, None) => match here.and_then(|here| here.relays) {
            Some(1) => return "this installation collects from one relay, not this one".to_owned(),
            Some(n) => {
                let n = fmt::count(n);
                return format!(
                    "it is none of the {n} relays that this installation collects from"
                );
            }
            None => NOT_COLLECTED,
        },
    };
    cause.to_owned()
}

/// Words in the place of a chart.
fn words(figure: Html) -> Chart {
    Chart {
        figure,
        ..Chart::default()
    }
}

/// The rounds of the last 30 closed days, or the words for none.
fn health(of: &Of<'_>, doc: &RelayDoc, last: i64) -> Chart {
    let days = doc.health_days.as_deref().unwrap_or_default();
    if days.is_empty() && !relay_facts::is_measured(doc) {
        let word = MissingWord::NotMeasured;
        return words(state::block(
            Some("Its health and its reach"),
            word,
            &of.why(word),
        ));
    }
    if days.is_empty() {
        return words(say("No closed day has a census round of this relay yet."));
    }
    let strip = chart::Health {
        relay: &doc.url,
        days: days.iter().map(day).collect(),
    };
    let frame = Frame {
        id: "health",
        what: "Census rounds of the relay",
        is_narrow: false,
    };
    let first = last + 1 - i64::try_from(DAYS).unwrap_or_default();
    chart::health_strip(&frame, first, DAYS, &[strip])
}

fn say(words: &str) -> Html {
    #[derive(Template)]
    #[template(source = r#"<p class="say">{{ words }}</p>"#, ext = "html")]
    struct Say {
        words: Html,
    }
    Html::of(&Say {
        words: fmt::said(words),
    })
}

pub(super) fn day(day: &HealthDay) -> chart::Day<'_> {
    chart::Day {
        day: &day.day,
        answered: day.answered,
        limited: day.limited,
        refused: day.refused,
        failed: day.failed,
        unknown: day.unknown,
        open_p50_ms: day.open_p50_ms,
        read_p50_ms: day.read_p50_ms,
    }
}

/// The events of each of the 30 days up to `to`, the last closed day of the count: a day with none is a zero.
fn events_of_days(days: &[DayEvents], to: &str) -> Chart {
    let Some(last) = Date::parse_day(to).filter(|_| !days.is_empty()) else {
        return words(say(
            "No event dated in these 30 days was seen on this relay.",
        ));
    };
    let of: BTreeMap<&str, u64> = days.iter().map(|d| (d.day.as_str(), d.events)).collect();
    let last = last.days();
    let first = last + 1 - i64::try_from(DAYS).unwrap_or_default();
    let values = (first..=last).map(|day| {
        let events = of.get(fmt::day(day).as_str()).copied();
        Value::Whole(fmt::float(events.unwrap_or_default()))
    });
    let frame = Frame {
        id: "events",
        what: "Events seen on the relay per day",
        is_narrow: false,
    };
    let plot = Plot {
        x: Axis::Days { first },
        period: "Day of the events",
        unit: "events",
    };
    let values: Vec<Value> = values.collect();
    chart::columns(&frame, &plot, &values)
}

/// What this installation is to the relay, for the person who runs it.
struct Operator<'a> {
    /// The refusal in force and the end of its pause.
    refused: Option<(Html, Option<Html>)>,
    /// Why it gets no live connection before its next probe.
    no_live: Option<Html>,
    agent: &'a str,
    /// What went on in the last 24 h, and what was asked today.
    day: Html,
    today: Option<Html>,
    operators: Option<&'a str>,
    contact: Option<(&'a str, Option<&'a str>)>,
}

impl<'a> Operator<'a> {
    fn new(doc: &RelayDoc, agent: &'a str, contact: Option<&'a str>) -> Operator<'a> {
        let form = cells::lines();
        let refused = relay_lines::refused(&doc.refused, &form).map(|line| {
            let until = doc.refused.paused_until_ms.map(|until| {
                let until = (form.clock)(until);
                fmt::said(&format!(
                    "The pause is respected: no request until {until}."
                ))
            });
            (fmt::said(&format!("Now: {line}.")), until)
        });
        let one = |n: u64, one: &str, many: &str| {
            format!("{} {}", fmt::count(n), if n == 1 { one } else { many })
        };
        let mut day = Vec::new();
        if let Some(live) = &doc.live {
            let (l, h) = (live.sockets.live, live.sockets.history);
            day.push(one(l.into(), "live socket", "live sockets"));
            day.push(one(h.into(), "history socket", "history sockets"));
        }
        day.push(one(doc.latency.checks, "check", "checks"));
        let received = doc.received.last_24h;
        day.push(one(received, "event received", "events received"));
        let today = doc.asked.as_ref().map(|asked| {
            let refusals: u64 = asked.refusals.values().sum();
            let connections = one(asked.connections, "connection", "connections");
            let requests = one(asked.requests, "request", "requests");
            let mut parts = vec![
                fmt::said(&format!("{} (UTC): {connections}", asked.day)),
                fmt::said(&requests),
                cells::with("{} of history", fmt::bytes(asked.history_bytes)),
                fmt::said(&one(refusals, "refusal", "refusals")),
            ];
            let answers = asked.refusals.iter();
            parts.extend(answers.map(|(answer, n)| {
                fmt::said(&format!("{} × {}", fmt::visible(answer), fmt::count(*n)))
            }));
            cells::dotted(&parts)
        });
        let no_live = doc.live.as_ref().and_then(|live| live.refuses());
        let no_live = no_live.map(|why| {
            fmt::said(&format!(
                "No live connection: this relay {why}. The next probe asks again."
            ))
        });
        Operator {
            refused,
            no_live,
            agent,
            day: fmt::said(&format!("In the last 24 h: {}", day.join(" · "))),
            today,
            operators: about::operators(agent),
            contact: contact.map(|contact| (contact, about::contact_href(contact))),
        }
    }

    /// The address of a page without its scheme: `bigbrotr.com/operators`.
    fn short(&self, url: &'a str) -> &'a str {
        url.split_once("://").map_or(url, |(_, rest)| rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: one day measured and one event seen have the word for one, in the answer of the page and in what a shared
    // link shows. Source of truth: the golden documents of docs/spec/api.md, with the two numbers written here.
    #[test]
    fn one_day_and_one_event() {
        let text = include_str!("../../../core/tests/golden/relay-1.json");
        let mut doc: RelayDoc = serde_json::from_str(text).unwrap();
        doc.collection.as_mut().unwrap().events_30d = Some(1);
        let text = include_str!("../../../core/tests/golden/stats.relay-1.json");
        let mut stats: StatsRelayDoc = serde_json::from_str(text).unwrap();
        stats.reach.as_mut().unwrap().days = 1;

        let shared = description(&doc, Some(&stats));
        assert!(
            shared.contains(" h measured in 1 day · 1 event seen in 30 days."),
            "{shared}"
        );
        let answer = answer(&doc, Some(&stats)).unwrap();
        let answer = answer.as_str();
        let one = r#"measured in <span class="d">1</span> day<"#;
        assert!(answer.contains(one), "{answer}");
        assert!(answer.contains("</b> event seen in 30 days"), "{answer}");
    }
}
