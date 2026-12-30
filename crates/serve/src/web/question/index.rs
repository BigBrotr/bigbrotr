//! `/stats`: every question in its group, with its answer now, from the one document `bigbrotr.stats/1`
//! (docs/spec/web.md#stats-index).

use std::collections::BTreeMap;
use std::time::SystemTime;

use askama::Template;
use axum::extract::State;
use bigbrotr_core::doc::{
    By, IndexItem, MissingWord, Network, Now, Period, Question as Of, RankSurface, Reference,
    RelayCount, RelayScope, RelaysBy, SUMMARY_ASKS, Sought, StatsIndexDoc, Theme, Unit, labels,
    questions_of_the_build,
};
use bigbrotr_core::time::Date;
use bigbrotr_core::{Level, unix_ms};
use bigbrotr_query::missing::{self, Part, Reason};
use bigbrotr_query::stats::{self, EventsAsk, GroupsAsk, Paging, Range, Since, Sort, When};
use bigbrotr_query::{KindsAsk, RankAsk, ReadError, RelayFilter};

use super::count::{kind_said, signed};
use super::{INDEX, named, said, words};
use crate::http::{App, Problem};
use crate::web::about::rank_said;
use crate::web::blocks::{Source, Title};
use crate::web::chart::{Axis, Frame, Plot, Series, Tables, Value, sparklines};
use crate::web::fmt;
use crate::web::head::{Context, Share, Visit};
use crate::web::home::{month_before, month_said};
use crate::web::html::Html;
use crate::web::map::{placed, scope_said};
use crate::web::page::{Page, Place};
use crate::web::person::Person;
use crate::web::state;

/// The groups, in the order of the page.
const THEMES: [Theme; 5] = [
    Theme::Published,
    Theme::Keys,
    Theme::Relays,
    Theme::Spread,
    Theme::Removal,
];

/// Why the answer of a question by month is not there yet.
const OF_A_MONTH: &str = "the number of a whole month is counted after the end of the month";

/// A reason of so many rows stands once, over the table.
const SHARED: usize = 3;

const HOW: [&str; 2] = [
    "The answer now is that of the last month that has ended, as this installation counted it after its last closed day.",
    "The small line has the 13 newest months that have ended. A change is on the month before; it has no percent when the two \
     were read from different parts of the relays.",
];

/// Why the arrival spread has no row in the first days, also after the first count
/// (docs/spec/statistics.md#arrival-spread).
const FIRST_WEEK: &str =
    "an event has 7 days to arrive on other relays, so the first numbers come in the second week";

/// The pages of a group that are no question of the list, each with an answer of its own here and the row that it has: the
/// first ones, or after every question.
fn others(theme: Theme) -> &'static [(usize, Other)] {
    match theme {
        Theme::Published => &[(1, Other::Page(Place::Kinds)), (LAST, Other::Summary)],
        Theme::Keys => &[(LAST, Other::Page(Place::Ranking))],
        Theme::Relays => &[
            (0, Other::Page(Place::Relays)),
            (LAST, Other::Page(Place::Map)),
        ],
        Theme::Spread | Theme::Removal => &[],
    }
}

const LAST: usize = usize::MAX;

/// A page that is no question of the list.
#[derive(Clone, Copy)]
enum Other {
    Page(Place),
    Summary,
}

impl Other {
    fn path(self) -> &'static str {
        match self {
            Other::Page(place) => place.path(),
            Other::Summary => SUMMARY,
        }
    }

    fn asks(self) -> String {
        match self {
            Other::Page(place) => place.with_answer(),
            Other::Summary => SUMMARY_ASKS.to_owned(),
        }
    }
}

/// The anchors of the groups that a group has taken the questions of, so a link to one of them still leads there.
fn earlier(theme: Theme) -> &'static [&'static str] {
    match theme {
        Theme::Published => &["size", "protocol", "money"],
        Theme::Relays => &["outbox"],
        Theme::Spread => &["speed"],
        Theme::Keys | Theme::Removal => &[],
    }
}

/// What the page of a question with no single number is.
fn a_list(question: &str) -> &'static str {
    match question {
        "cited" => "a list of events",
        "overlap" | "relay-reach" | "deletion-compliance" | "spot-checks" | "selective-absence" => {
            OF_RELAYS
        }
        _ => "its numbers are on its page",
    }
}

const SUMMARY: &str = "/stats/summary";

const OF_RELAYS: &str = "a list of relays";

/// One question of the page.
struct Row {
    asks: String,
    href: Option<String>,
    /// The answer now, or the word in its place.
    now: Html,
    /// Why there is none, where the page does not say it over the table.
    why: Option<String>,
    /// Where the answer of a question with no page is.
    elsewhere: Option<Html>,
    /// The small line of its newest months.
    line: Option<Html>,
    change: Html,
    /// Its own last day, where it is behind the others.
    complete: Option<String>,
}

struct Group {
    token: &'static str,
    name: &'static str,
    earlier: &'static [&'static str],
    rows: Vec<Row>,
}

#[derive(Template)]
#[template(path = "stats.html")]
struct Index {
    page: Page,
    title: Html,
    notice: Option<Html>,
    /// Each word that stands in many rows, and why.
    reasons: Vec<(Html, String)>,
    groups: Vec<Group>,
}

impl Index {
    /// `22 questions in 5 groups`.
    fn count(&self) -> Html {
        let of = |n: usize, one| {
            let n = u64::try_from(n).unwrap_or(u64::MAX);
            format!("{} {}", fmt::count(n), fmt::things(n, one))
        };
        let questions = self.groups.iter().map(|group| group.rows.len()).sum();
        fmt::said(&format!(
            "{} in {}",
            of(questions, "question"),
            of(self.groups.len(), "group")
        ))
    }
}

/// Why a question has no number.
#[derive(Clone)]
struct Silent {
    label: &'static str,
    /// None where the notice of the page says it.
    why: Option<String>,
}

/// Where the answer of a question with no page is.
#[derive(Template)]
#[template(
    source = r#"no page yet: read it {% if let Some(document) = document %}as <a href="{{ document }}">JSON</a>, or {% endif %}in a terminal with <code>bigbrotr stats {{ question }}</code>"#,
    ext = "html"
)]
struct Elsewhere<'a> {
    /// None where this serve has no answer of it.
    document: Option<String>,
    question: &'a str,
}

pub(in crate::web) async fn index(
    State(app): State<std::sync::Arc<App>>,
    visit: Visit,
    tables: Tables,
) -> Result<Html, Problem> {
    let doc = stats::index(visit.query(), visit.budget()).await?;
    let mut silent: BTreeMap<&str, Silent> = BTreeMap::new();
    if !doc.missing.0.is_empty() {
        let here = visit.query().collection().await?;
        for (path, word) in &doc.missing.0 {
            // `events` or `events.now`
            let question = path.split('.').next().unwrap_or(path);
            let part = if [Of::RelayReach, Of::RelayCensus]
                .map(Of::word)
                .contains(&question)
            {
                Part::Census
            } else {
                Part::Record
            };
            let at_meta = (*word == MissingWord::NotMeasured).then(|| at_meta(&visit, question));
            let own = doc.items.iter().find(|item| item.question == question);
            let is_of_week = own.is_some_and(|item| item.first_day.is_some());
            let why = match at_meta.flatten() {
                Some(kinds) => format!("{kinds} at the level meta, without the tags that it needs"),
                None if is_of_week => FIRST_WEEK.to_owned(),
                None if *word == MissingWord::NotYet && is_of_months(question) => {
                    OF_A_MONTH.to_owned()
                }
                None => missing::reason(*word, part, &here).text,
            };
            let is_next = why == missing::FIRST_COUNT;
            // the label says "after the next count"
            let label = if *word == MissingWord::NotYet && !is_next {
                "not yet"
            } else {
                word.label()
            };
            // the notice has the hour of the first count
            let why = (!is_next || doc.first_count.is_none()).then_some(why);
            silent.insert(question, Silent { label, why });
        }
    }
    // the document has the requests, which are counted without their tags
    let deletions = Of::Deletions.word();
    if let Some(kinds) = at_meta(&visit, deletions) {
        silent.entry(deletions).or_insert_with(|| Silent {
            label: MissingWord::NotMeasured.label(),
            why: Some(format!(
                "{kinds} at the level meta, without the tags that name what to delete"
            )),
        });
    }
    let has_geo = app.installation.about.geo;
    let answers = answers(&visit, &doc, &silent, has_geo).await;
    let base = Page {
        tables,
        ..visit.at(Place::Statistics)
    };
    Ok(page(visit.context(), base, &doc, &silent, &answers))
}

/// The answers of `others` by their path. A read that fails takes its own row alone.
type Answers = BTreeMap<&'static str, Result<Html, Silent>>;

async fn answers(
    visit: &Visit,
    doc: &StatsIndexDoc,
    silent: &BTreeMap<&str, Silent>,
    has_geo: bool,
) -> Answers {
    let of_events = silent.get(Of::Events.word());
    let events = doc.items.iter().find(|i| i.question == Of::Events.word());
    let month = events
        .and_then(|item| item.now.as_ref())
        .map(|now| &*now.start);
    // a page that this serve does not have has no row
    let has = |path| visit.context().to(path, "").is_some();
    let none = || match of_events {
        Some(silent) => Err(silent.clone()),
        None => Ok(Html::text("none in the last two months")),
    };
    let map = async {
        match has(Place::Map.path()) {
            true => Some((
                Place::Map.path(),
                most_relays(visit, has_geo).await.map_err(|e| unread(&e)),
            )),
            false => None,
        }
    };
    let kinds = async {
        // the kinds so far stand for the months only while the first of them is not over
        let not_collected = MissingWord::NotCollected.label();
        let is_early = of_events.is_some_and(|of| of.label != not_collected);
        if !has(Place::Kinds.path()) {
            return None;
        }
        let read = match month {
            Some(month) => largest_of(visit, month).await,
            None if is_early => largest_so_far(visit).await,
            None => Ok(None),
        };
        let said = match read {
            Ok(said) => said.map_or_else(none, Ok),
            Err(e) => Err(unread(&e)),
        };
        Some((Place::Kinds.path(), said))
    };
    let rank = async {
        match has(Place::Ranking.path()) {
            true => Some((Place::Ranking.path(), first_key(visit).await)),
            false => None,
        }
    };
    let then = async { (kinds.await, rank.await) };
    let (map, (kinds, rank)) = visit.both(map, then).await;
    let moved = moved(doc).unwrap_or_else(|| {
        Err(of_events.cloned().unwrap_or(Silent {
            label: "not yet",
            why: Some("a change needs two months that have ended".to_owned()),
        }))
    });
    let summary = Some((SUMMARY, moved));
    [summary, map, kinds, rank].into_iter().flatten().collect()
}

/// A read that failed, in the words of its problem.
fn unread(e: &ReadError) -> Silent {
    Silent {
        label: "not read this time",
        why: Some(fmt::visible(&Problem::of(e).doc("").title)),
    }
}

/// What the numbers of this page did since the period before; `None` while none has one before it. A number that was read
/// from other relays says nothing of the network, and where all of them were, that is why no change is here.
fn moved(doc: &StatsIndexDoc) -> Option<Result<Html, Silent>> {
    let now = doc.items.iter().filter_map(|item| item.now.as_ref());
    let now = now.filter_map(|now| Some((now.change?, now.coverage_changed == Some(true))));
    let (other, own): (Vec<_>, Vec<_>) = now.partition(|(_, is_of_others)| *is_of_others);
    if own.is_empty() {
        return (!other.is_empty()).then(|| {
            Err(Silent {
                label: "no change to give",
                why: Some("the last two months were read from other relays".to_owned()),
            })
        });
    }
    let of = |is: fn(f64) -> bool| own.iter().filter(|(change, _)| is(*change)).count();
    let (rose, fell) = (of(|change| change > 0.0), of(|change| change < 0.0));
    let moves = match own.len() - rose - fell {
        0 => format!("{rose} rose and {fell} fell"),
        same => format!("{rose} rose, {fell} fell and {same} stayed the same"),
    };
    let numbers = fmt::counted(own.len(), "number");
    let said = format!("of the {numbers} here that have a change, {moves}");
    Some(Ok(fmt::said(&said)))
}

/// The answer of a row in one sentence: a name, which leads to its page where this serve has one, and what it has.
fn leads(name: Html, href: Option<String>, words: Html) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<b>{% if let Some(href) = href %}<a href="{{ href }}">{{ name }}</a>{% else %}{{ name }}{% endif %}</b> {{ words }}"#,
        ext = "html"
    )]
    struct Leads {
        name: Html,
        href: Option<String>,
        words: Html,
    }
    Html::of(&Leads { name, href, words })
}

/// The country with the most relays, and with no place for any of them the network. The countries are those of the
/// clearnet: an overlay relay has no address to place.
async fn most_relays(visit: &Visit, has_geo: bool) -> Result<Html, ReadError> {
    let (q, budget) = (visit.query(), visit.budget());
    let clearnet = RelayFilter {
        network: vec![Network::Clearnet],
        ..RelayFilter::default()
    };
    let countries = q.relay_counts(&clearnet, RelaysBy::Country, budget).await?;
    // an installation that collects none has the known ones
    let of = |field: &str, counts: &[&RelayCount], scope: RelayScope, end: &str| {
        let value = counts.first()?.value.as_deref()?;
        let scope = scope_said(scope);
        let list = format!("?{field}={value}&scope={scope}");
        let words = format!("{}{end}", most(counts, scope)?);
        let href = visit.context().to("/relays", &list);
        Some(leads(Html::text(value), href, fmt::said(&words)))
    };
    // the registry keeps the places of a database that the configuration no longer names, and the map shows none of them
    let placed = if has_geo {
        placed(&countries.items)
    } else {
        Vec::new()
    };
    if let Some(said) = of("country", &placed, countries.scope, " with a place") {
        return Ok(said);
    }
    let every = RelayFilter::default();
    let networks = q.relay_counts(&every, RelaysBy::Network, budget).await?;
    let counts: Vec<&RelayCount> = networks.items.iter().collect();
    let said = of("network", &counts, networks.scope, "");
    Ok(said.unwrap_or_else(|| Html::text(&format!("no {} relay yet", scope_said(networks.scope)))))
}

/// What stands after the name of the first of `counts`, which have the most relays first: with two that have as many, no
/// one of them has the most.
fn most(counts: &[&RelayCount], scope: &str) -> Option<String> {
    let first = counts.first()?.relays;
    let all: u64 = counts.iter().map(|count| count.relays).sum();
    let equal = counts.iter().filter(|count| count.relays == first).count();
    let relays = format!("{} {scope} {}", fmt::count(all), fmt::things(all, "relay"));
    Some(match equal.saturating_sub(1) {
        0 => format!("has the most: {} of {relays}", fmt::count(first)),
        more => format!(
            "and {more} more have the most: {} each of {relays}",
            fmt::count(first)
        ),
    })
}

/// The kind with the most events of the month that starts with the day `month`, as `/kinds` has it first.
async fn largest_of(visit: &Visit, month: &str) -> Result<Option<Html>, ReadError> {
    let month = month.get(..7).unwrap_or(month);
    let Ok(at) = When::parse(month) else {
        return Ok(None);
    };
    let ask = EventsAsk {
        range: Range {
            since: Since::At(at),
            until: Some(at),
        },
        groups: GroupsAsk {
            by: By::Kind,
            ..GroupsAsk::default()
        },
        sort: Sort::Events,
        period: Some(Period::Month),
        compare: None,
        as_of: None,
        without_disk: true,
    };
    // the second one says whether the first is alone
    let two = Paging {
        limit: 2,
        after: None,
    };
    let doc = stats::events(visit.query(), &ask, two, visit.budget()).await?;
    let items = doc.items.iter().flatten();
    let kinds: Vec<(u16, u64)> = items
        .filter_map(|item| Some((item.group.kind?, item.numbers.events)))
        .collect();
    let events = |n| {
        let events = fmt::counted(n, "event");
        fmt::said(&format!("{events}, {}", month_said(month)))
    };
    Ok(largest(visit.context(), &kinds, "", events))
}

/// The largest kind of everything stored, as the home has it before the first counted month.
async fn largest_so_far(visit: &Visit) -> Result<Option<Html>, ReadError> {
    let found = match visit.query().largest_kinds(2, visit.budget()).await {
        Ok(found) => found,
        Err(ReadError::QueryTooBroad { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let kinds: Vec<(u16, u64)> = found.kinds.iter().map(|of| (of.kind, of.count)).collect();
    let events = |n| so_far(n, found.is_about);
    Ok(largest(visit.context(), &kinds, " so far", events))
}

/// `about 41.5 M events`: rounded, as the home and `/kinds` have it.
fn so_far(n: u64, is_about: bool) -> Html {
    #[derive(Template)]
    #[template(
        source = "{% if is_about %}about {% endif %}{{ events }} {{ things }}",
        ext = "html"
    )]
    struct SoFar {
        is_about: bool,
        events: Html,
        things: String,
    }
    Html::of(&SoFar {
        is_about,
        events: fmt::rounded(n),
        things: fmt::things(n, "event"),
    })
}

/// The first of `kinds`, which have the most events first, with what `events` says of its number. With two that have as
/// many, no one of them has the most.
fn largest(
    context: &Context,
    kinds: &[(u16, u64)],
    when: &str,
    events: impl Fn(u64) -> Html,
) -> Option<Html> {
    #[derive(Template)]
    #[template(source = "{{ most }}{{ when }}: {{ events }}", ext = "html")]
    struct Most<'a> {
        most: &'static str,
        when: &'a str,
        events: Html,
    }
    let (kind, n) = *kinds.first()?;
    let is_alone = kinds.get(1).is_none_or(|(_, other)| *other < n);
    let most = match is_alone {
        true => "has the most",
        false => "is one of those with the most",
    };
    let words = Html::of(&Most {
        most,
        when,
        events: events(n),
    });
    let name = fmt::said(&kind_said(kind));
    Some(leads(name, context.kind(kind), words))
}

/// The first key of the ranking, or why there is none, in the words of `/about`.
async fn first_key(visit: &Visit) -> Result<Html, Silent> {
    let every = RankAsk::default();
    let doc = match visit.query().rank(&every, 1, None, visit.budget()).await {
        Ok(doc) => doc,
        Err(e) => {
            let doc = Problem::of(&e).doc("");
            let state = match doc.what {
                Some(Sought::Ranking) => Some(RankSurface::NoSeeds),
                _ => doc.state,
            };
            return Err(state.map_or_else(
                || unread(&e),
                |state| Silent {
                    label: rank_said(state).1,
                    why: (doc.failed.as_ref())
                        .map(|failed| failed.clause(unix_ms(SystemTime::now()))),
                },
            ));
        }
    };
    let first = doc.items.first();
    let first = first.and_then(|key| Some((Person::of(&key.pubkey, None)?, key.name.as_deref())));
    let Some((person, name)) = first else {
        return Err(Silent {
            label: rank_said(RankSurface::NoConvergedRun).1,
            why: None,
        });
    };
    // the name stands beside the key and never in its place: anybody can write any name
    #[derive(Template)]
    #[template(
        source = r#"{{ first }}{% if let Some(name) = name %}, and names itself <span lang="">{{ name }}</span>{% endif %}"#,
        ext = "html"
    )]
    struct First {
        first: Html,
        name: Option<String>,
    }
    let words = format!("is the first of {}", fmt::counted(doc.nodes, "key"));
    let has_page = visit.context().leads(crate::web::author::PATH);
    let href = has_page.then(|| person.path());
    Ok(Html::of(&First {
        first: leads(Html::text(&person.short()), href, fmt::said(&words)),
        name: name.map(fmt::visible),
    }))
}

/// Whether the answer of `question`, or each item of it, is of a whole month. The arrival spread has its month while it
/// runs, from the first week on.
fn is_of_months(question: &str) -> bool {
    if question == Of::ArrivalSpread.word() {
        return false;
    }
    let built = named(&question.replace('-', "_")).and_then(|of| of.built.as_ref());
    built.is_some_and(|built| built.headline.is_some() || built.periods == [Period::Month])
}

/// The kinds that `question` reads and that are stored without their tags.
fn at_meta(visit: &Visit, question: &str) -> Option<String> {
    let needs: &[u16] = match question {
        "deletions" | "deletion-compliance" => &[5, 62],
        "zaps" => Reference::Zap.kinds(),
        "cited" => Reference::Any.kinds(),
        _ => return None,
    };
    let ask = KindsAsk {
        kinds: needs.to_vec(),
        ..KindsAsk::default()
    };
    let now_ms = unix_ms(std::time::SystemTime::now());
    let doc = visit.query().kinds(&ask, now_ms).ok()?;
    let low = doc.items.iter().filter(|item| item.level == Level::Meta);
    let low: Vec<String> = low.map(|item| item.kind_min.to_string()).collect();
    match low.as_slice() {
        [] => None,
        [one] => Some(format!("kind {one} is stored")),
        many => Some(format!("kinds {} are stored", many.join(", "))),
    }
}

/// The number of a question with the label of its field, and its month.
fn answer(item: &IndexItem, now: &Now) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"<b>{{ value }}</b> {{ label }}, {{ month }}{% if is_low %}, low coverage{% endif %}"#,
        ext = "html"
    )]
    struct Answer {
        value: Html,
        label: String,
        month: Html,
        is_low: bool,
    }
    // the name of the document in the list of the core
    let document = format!("stats.{}", item.question.replace('-', "_"));
    let label = labels(&document).get(&format!("items[].{}", now.field));
    let label = label.map_or_else(|| now.field.clone(), |label| label.to_lowercase());
    Html::of(&Answer {
        value: number(now.unit, now.value.0),
        label,
        month: fmt::said(&month_said(now.start.get(..7).unwrap_or(&now.start))),
        is_low: now.low_coverage == Some(true),
    })
}

/// A value of the log in the form of its unit.
pub(super) fn number(unit: Unit, value: f64) -> Html {
    match unit {
        Unit::Share => fmt::share(value),
        Unit::Bytes => fmt::bytes(fmt::whole(value)),
        Unit::Events | Unit::EventsOnRelays | Unit::Authors | Unit::Keys | Unit::Relays => {
            fmt::number(fmt::whole(value))
        }
    }
}

/// A name in the head of a list of numbers of many units, with its own: "Notes on one relay only (%)".
pub(super) fn with_unit(name: &str, unit: Unit) -> String {
    let unit = match unit {
        Unit::Share => "%",
        Unit::Bytes => "bytes",
        Unit::Events | Unit::EventsOnRelays => "events",
        Unit::Authors | Unit::Keys => "keys",
        Unit::Relays => "relays",
    };
    format!("{name} ({unit})")
}

fn first_of(now: &Now) -> Option<i64> {
    Some(Date::parse_day(&now.start)?.days())
}

fn page(
    context: &Context,
    base: Page,
    doc: &StatsIndexDoc,
    silent: &BTreeMap<&str, Silent>,
    answers: &Answers,
) -> Html {
    let complete_to = doc
        .items
        .iter()
        .filter_map(|item| item.complete_to.as_deref())
        .max();
    // the small lines end with the newest month of all of them
    let with_line: Vec<(&IndexItem, &Now, i64)> = doc
        .items
        .iter()
        .filter_map(|item| {
            let now = item.now.as_ref()?;
            Some((item, now, first_of(now)?))
        })
        .collect();
    let newest = with_line
        .iter()
        .map(|(.., at)| *at)
        .max()
        .unwrap_or_default();
    let months_to = |at: i64| {
        (0..)
            .take_while(|back| month_before(newest, *back) > at)
            .count()
    };
    let longest = with_line
        .iter()
        .map(|(_, now, at)| now.series.len() + months_to(*at));
    let n = longest.max().unwrap_or(0);
    let names: Vec<String> = with_line
        .iter()
        .map(|(item, now, _)| with_unit(&item.asks, now.unit))
        .collect();
    let series: Vec<Series<'_>> = with_line
        .iter()
        .zip(&names)
        .map(|((_, now, at), name)| {
            let after = months_to(*at);
            let before = n.saturating_sub(now.series.len() + after);
            let own = now.series.iter().enumerate().map(|(k, value)| {
                let is_last = k + 1 == now.series.len();
                let share = now.unit == Unit::Share;
                let value = value.map(|v| if share { v.0 * 100.0 } else { v.0 });
                match value {
                    None => Value::None("not shown"),
                    Some(v) if is_last && now.low_coverage == Some(true) => Value::Low(v),
                    Some(v) => Value::Whole(v),
                }
            });
            let values = std::iter::repeat_n(Value::None("not shown"), before)
                .chain(own)
                .chain(std::iter::repeat_n(Value::None("not counted yet"), after));
            Series {
                name,
                values: values.collect(),
            }
        })
        .collect();
    let back = i64::try_from(n.saturating_sub(1)).unwrap_or_default();
    let (year, month, _) = fmt::civil(month_before(newest, back));
    let frame = Frame {
        id: "months",
        what: "The answer of each question by month",
        is_narrow: true,
    };
    let plot = Plot {
        x: Axis::Months { year, month },
        period: "Month",
        unit: "",
    };
    let lines = sparklines(&frame, &plot, &series);
    let line_of = |item: &IndexItem| {
        let at = with_line
            .iter()
            .position(|(of, ..)| of.question == item.question);
        at.and_then(|at| lines.lines.get(at)).cloned()
    };

    let reason_of = |item: &IndexItem| {
        let silent = silent.get(&*item.question);
        let silent = silent.filter(|_| item.now.is_none())?;
        Some((silent.label, silent.why.as_deref()?))
    };
    let mut reasons: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    let beside = answers.values().filter_map(|read| {
        let silent = read.as_ref().err()?;
        Some((silent.label, silent.why.as_deref()?))
    });
    for reason in doc.items.iter().filter_map(reason_of).chain(beside) {
        *reasons.entry(reason).or_default() += 1;
    }
    reasons.retain(|_, rows| *rows >= SHARED);

    let row = |item: &IndexItem| {
        let path = format!("{INDEX}/{}", item.question);
        let href = context.to(&path, "");
        let silent = silent.get(&*item.question);
        let change = item.now.as_ref().and_then(|now| {
            let (_, month, _) = fmt::civil(month_before(first_of(now)?, 1));
            // the change of a share would read as points
            let share = (now.unit == Unit::Share).then(|| now.series.iter().rev().nth(1));
            let share = share.flatten().copied().flatten();
            Some(match now.coverage_changed {
                Some(true) => Html::text("read from other relays"),
                _ if let Some(before) = share => fmt::said(&format!(
                    "{}: {} %",
                    fmt::month_name(month),
                    fmt::percent(before.0)?
                )),
                _ => fmt::said(&format!(
                    "{} on {}",
                    signed(now.change?),
                    fmt::month_name(month)
                )),
            })
        });
        // the number stands for its last two ended months, and neither has an event
        let is_counted = named(&item.question.replace('-', "_"))
            .and_then(|of| of.built.as_ref()?.headline)
            .is_some();
        let nowhere = if is_counted {
            "none in the last two months: see its page"
        } else if href.is_some() {
            a_list(&item.question)
        } else {
            "no single number"
        };
        let elsewhere = href.is_none().then(|| {
            let document = item.links.self_.clone().filter(|_| silent.is_none());
            Html::of(&Elsewhere {
                document: document.and_then(|document| context.json(document)),
                question: &item.question,
            })
        });
        Row {
            asks: item.asks.clone(),
            href,
            elsewhere,
            now: match (&item.now, silent) {
                (Some(now), _) => answer(item, now),
                (None, Some(silent)) => state::unknown(silent.label),
                (None, None) => Html::text(nowhere),
            },
            why: reason_of(item)
                .filter(|reason| !reasons.contains_key(reason))
                .map(|(_, why)| why.to_owned()),
            line: line_of(item),
            change: change.unwrap_or_default(),
            complete: item
                .complete_to
                .as_ref()
                .filter(|day| Some(day.as_str()) < complete_to)
                .map(|day| said(day)),
        }
    };
    let groups = THEMES.into_iter().map(|theme| {
        let (token, name) = words(theme);
        // the question about one relay is asked on the page of each, and the list of the relays leads to them
        let in_list =
            |item: &&IndexItem| item.links.self_.is_none() && context.leads(Place::Relays.path());
        let own = doc.items.iter().filter(|item| item.theme == theme);
        let mut rows: Vec<Row> = own.filter(|item| !in_list(item)).map(row).collect();
        for (at, other) in others(theme) {
            let path = other.path();
            let Some(href) = context.to(path, "") else {
                continue;
            };
            let (now, silent) = match answers.get(path) {
                Some(Ok(said)) => (said.clone(), None),
                Some(Err(silent)) => (state::unknown(silent.label), Some(silent)),
                None if matches!(other, Other::Page(Place::Relays)) => {
                    (Html::text(OF_RELAYS), None)
                }
                None => continue,
            };
            let why = silent.and_then(|silent| {
                let why = silent.why.as_deref()?;
                (!reasons.contains_key(&(silent.label, why))).then(|| why.to_owned())
            });
            let row = Row {
                asks: other.asks(),
                href: Some(href),
                now,
                why,
                elsewhere: None,
                line: None,
                change: Html::default(),
                complete: None,
            };
            rows.insert((*at).min(rows.len()), row);
        }
        Group {
            token,
            name,
            earlier: earlier(theme),
            rows,
        }
    });
    let groups: Vec<Group> = groups.filter(|group| !group.rows.is_empty()).collect();
    let as_of_ms = complete_to
        .and_then(Date::parse_day)
        .map(|day| (day.days() + 1) * fmt::DAY_MS);
    let notice = doc.first_count.as_ref().map(|first| {
        // the questions that do not read the table that failed have their numbers without it
        let others = first
            .failed
            .as_ref()
            .map_or("", |_| ". The others come here one after the other");
        let (text, fix) = (format!("{}{others}", first.when()), None);
        state::block("The statistics", first.word(), &Reason { text, fix })
    });
    let facts = complete_to.map(|day| fmt::said(&format!("complete to {}", said(day))));
    Html::of(&Index {
        title: Title {
            facts: facts.into_iter().collect(),
            ..Title::at(Place::Statistics)
        }
        .into(),
        notice,
        reasons: reasons
            .keys()
            .map(|(label, why)| (state::unknown(label), (*why).to_owned()))
            .collect(),
        groups,
        page: Page {
            as_of_ms,
            // before the first number there is no month to list
            numbers: (n > 0).then_some(lines.numbers).into_iter().collect(),
            method: HOW.map(fmt::said).into(),
            sources: vec![Source {
                json: context.json("/v1/stats".to_owned()),
                ..Source::new(&["bb.headline_log"], as_of_ms.unwrap_or_default())
            }],
            cli: Some("bigbrotr stats".to_owned()),
            share: Some(Share {
                path: INDEX.to_owned(),
                description: format!(
                    "{} questions about Nostr, each with the answer of one installation.",
                    questions_of_the_build().count()
                ),
            }),
            ..base
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: one place of many with as many relays is not said to have the most. Source of truth: the counts written here.
    #[test]
    fn equal_places_share_the_most() {
        let of = |relays: &[u64]| {
            let count = |relays| RelayCount {
                value: Some("DE".to_owned()),
                relays,
                addresses: None,
                addresses_cdn: None,
            };
            let counts: Vec<RelayCount> = relays.iter().copied().map(count).collect();
            most(&Vec::from_iter(&counts), "known")
        };
        for (counts, said) in [
            (&[3, 2][..], "has the most: 3 of 5 known relays"),
            (&[1], "has the most: 1 of 1 known relay"),
            (
                &[2, 2, 2, 1],
                "and 2 more have the most: 2 each of 7 known relays",
            ),
        ] {
            assert_eq!(of(counts).as_deref(), Some(said));
        }
        assert_eq!(of(&[]), None);
    }

    // Property: each theme has a group on the page, in the order of the specification, so no way to it leads nowhere.
    // Source of truth: the table of docs/spec/web.md#stats-index.
    #[test]
    fn every_theme_has_its_place() {
        let spec = include_str!("../../../../../docs/spec/web.md");
        let mut from = 0;
        for theme in THEMES {
            let (token, name) = words(theme);
            let row = format!("| {name} | `{token}` |");
            let at = spec[from..].find(&row);
            from += at.unwrap_or_else(|| panic!("{row}, after {from}"));
        }
    }

    // Property: the kind with the most events is named alone only where it is alone, and a number of everything stored is
    // rounded, with "about" where it comes from the index. Source of truth: docs/spec/web.md#stats-index, and the numbers here.
    #[test]
    fn no_kind_has_the_most_beside_an_equal() {
        let said = |kinds: &[(u16, u64)], is_about| {
            let of = largest(&Context::default(), kinds, " so far", |n| {
                so_far(n, is_about)
            });
            let html = of.unwrap();
            let parts = html.as_str().split('<');
            let text = parts.map(|part| part.split_once('>').map_or(part, |(_, text)| text));
            text.collect::<String>().replace("&nbsp;", " ")
        };
        for (kinds, is_about, words) in [
            (
                &[(1, 52), (7, 52)][..],
                false,
                "is one of those with the most so far: 52 events",
            ),
            (&[(1, 52), (7, 51)], false, "has the most so far: 52 events"),
            (&[(1, 1)], false, "has the most so far: 1 event"),
            (
                &[(1, 41_512_332), (7, 9)],
                true,
                "has the most so far: about 41.5 M events",
            ),
        ] {
            let text = said(kinds, is_about);
            assert!(
                text.starts_with("kind 1") && text.ends_with(words),
                "{text}"
            );
        }
        assert!(largest(&Context::default(), &[], "", |n| so_far(n, false)).is_none());
    }

    // Property: a question whose page this serve does not have is no plain text: its row has the command of its answer.
    // Source of truth: the golden document of docs/spec/api.md#res-stats-index, and a serve with no page.
    #[test]
    fn a_question_with_no_page_says_where_its_answer_is() {
        let doc = include_str!("../../../../core/tests/golden/stats-1.json");
        let doc: StatsIndexDoc = serde_json::from_str(doc).unwrap();
        let nowhere = Context::default();
        let page = page(
            &nowhere,
            Page::default(),
            &doc,
            &BTreeMap::new(),
            &Answers::new(),
        );
        for item in &doc.items {
            let command = format!(
                "no page yet: read it in a terminal with <code>bigbrotr stats {}</code>",
                item.question
            );
            assert!(page.as_str().contains(&command), "{command}: {page}");
        }
    }
}
