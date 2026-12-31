//! `/kinds/{kind}`: one kind (docs/spec/web.md#kinds): what it is, how much of it there is, who signs it and where it is
//! held. Its numbers are those of the documents of the questions with `kinds` of this one.

use std::time::SystemTime;

use askama::Template;
use axum::extract::{Path, RawQuery};
use bigbrotr_core::doc::{
    AuthorVolumeDoc, By, Compare, CountBy, KindItem, LEFT_OUT, MissingWord, Period, ReplicationDoc,
    StatsDelayDoc, StatsEventsDoc,
};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::Date;
use bigbrotr_core::{Level, unix_ms};
use bigbrotr_query::missing::Part;
use bigbrotr_query::stats::{
    self, AuthorVolumeAsk, DelayAsk, EventsAsk, GIFT_WRAP, GroupsAsk, Range, ReplicationAsk, Sort,
};
use bigbrotr_query::{KindsAsk, ReadError};

use super::author_volume::Volume;
use super::count::{Denominator, Then, reading, then_said};
use super::delay::of_month;
use super::events::months_with_events;
use super::kind_list;
use super::over_time::{Line, MOST_DAYS, OverTime};
use super::own::Own;
use super::periods::{Periods, State, is_low, months_failed};
use super::{Counted, behind, no_document, not_yet, unfinished, unread};
use crate::http::Problem;
use crate::http::params::{self, Params};
use crate::web::address::Address;
use crate::web::blocks::{Notice, Source, Tile, Tiles, Title};
use crate::web::chart::{Chart, Tables};
use crate::web::fmt::{self, DAY_MS};
use crate::web::head::{Context, Share, Visit};
use crate::web::home::{all, month_said};
use crate::web::html::Html;
use crate::web::page::{Page, Place};
use crate::web::state;

pub(super) const PATH: &str = "/kinds/{kind}";

const HOW: [&str; 6] = [
    "An event counts once, however many relays had it, in the month that its author wrote in it (created_at).",
    "Keys: the keys with an event of the kind in the month. One person can hold many keys. A month is counted after its end.",
    "Relays: those that this installation saw with the event at any time, for the median event of the month.",
    "First live arrival: the time from the date of the event to the moment when a relay sent it here while this \
     installation listened, by its step.",
    fmt::CHANGE,
    fmt::LOW,
];

/// The documents of the kind.
struct Read {
    events: StatsEventsDoc,
    keys: Result<AuthorVolumeDoc, ReadError>,
    month: Option<OfMonth>,
}

/// The month of the numbers.
struct OfMonth {
    /// `2026-11`.
    month: String,
    relays: Result<ReplicationDoc, ReadError>,
    /// `None`: the question refuses the kind by name.
    delay: Option<Result<StatsDelayDoc, ReadError>>,
}

/// A chart in the page.
struct Block {
    id: &'static str,
    head: &'static str,
    chart: Html,
}

#[derive(Template)]
#[template(path = "kind.html")]
struct KindPage {
    page: Page,
    /// The list of the kinds.
    list: Option<String>,
    title: Html,
    notices: Vec<Html>,
    tiles: Option<Html>,
    charts: Vec<Block>,
    denominator: Option<Html>,
    /// The page has the numbers of the kind; else its events here are those of another way in.
    has_numbers: bool,
    /// The list of its events.
    events: Option<String>,
    kind: u16,
}

/// `GET /kinds/{kind}`.
pub(super) async fn kind(
    visit: Visit,
    Path(kind): Path<String>,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Html, Problem> {
    p.one("tables", params::word::<String>);
    p.done()?;
    // one address for each: 01 and +1 are none
    let number = kind.parse::<u16>().ok();
    let Some(kind) = number.filter(|number| number.to_string() == kind) else {
        return Err(Problem::no_route("a kind is a number from 0 to 65535"));
    };
    let now_ms = unix_ms(SystemTime::now());
    let asks = KindsAsk {
        kinds: vec![kind],
        families: Vec::new(),
    };
    let registry = visit.query().kinds(&asks, now_ms)?;
    let Some(of) = registry.items.first() else {
        return Err(Problem::no_route("the registry has no such kind"));
    };
    let own = Own {
        path: PATH,
        address: Address::of(&params::pairs(query.as_deref().unwrap_or_default())?),
        today: now_ms.div_euclid(DAY_MS),
        page: params::Page::default(),
    };
    let base = Page {
        tables,
        ..visit.page(titled(of)).going_on(Place::Kinds.go_on())
    };
    let mut notices = Vec::new();
    let mut read = None;
    if of.level == Level::Skip {
        notices.push(
            Notice {
                lead: format!("Kind {kind} is not collected by this installation"),
                ..Notice::default()
            }
            .into(),
        );
    } else {
        match self::read(&visit, &own, kind).await {
            Ok(found) => match state::word("items", &found.events.missing) {
                Some(word) => {
                    let here = visit.query().collection().await?;
                    let why = visit.context().why(word, Part::Record, &here);
                    notices.push(state::block(Some(NUMBERS), word, &why));
                }
                None => read = Some(found),
            },
            Err(ReadError::NoStatistics(first)) => {
                notices.push(not_yet(visit.context(), Some(NUMBERS), &first))
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(shown(&visit, base, &own, of, read.as_ref(), notices))
}

/// What the page has, in the sentence that says why it has none.
const NUMBERS: &str = "The numbers of the kind";

async fn read(visit: &Visit, own: &Own, kind: u16) -> Result<Read, ReadError> {
    let (q, budget) = (visit.query(), visit.budget());
    let groups = GroupsAsk {
        by: By::Kind,
        kinds: vec![kind],
        families: Vec::new(),
    };
    let events = EventsAsk {
        range: Range::default(),
        groups: groups.clone(),
        sort: Sort::Start,
        period: Some(Period::Month),
        compare: Some(Compare::Previous),
        as_of: None,
        without_disk: true,
    };
    let keys = AuthorVolumeAsk {
        range: Range::default(),
        groups,
        sort: Sort::Start,
        compare: Some(Compare::Previous),
        as_of: None,
    };
    let events = stats::events(q, &events, all(), budget);
    let keys = stats::author_volume(q, &keys, all(), budget);
    let (events, keys) = visit.both(events, keys).await;
    let events = events?;
    let as_of = &events.citation.cut.as_of;
    let month = own.month_of_answer(as_of, (&events, None), months_with_events);
    // with no event in any month there is nothing to ask of one
    let month = match month.filter(|_| !months_with_events(&events).is_empty()) {
        Some((month, range)) => {
            let relays = ReplicationAsk {
                range,
                kinds: vec![kind],
                count_by: CountBy::SeenAtAnyTime,
                compare: None,
                as_of: None,
            };
            let delay = DelayAsk {
                range,
                kinds: vec![kind],
                as_of: None,
            };
            let relays = stats::replication(q, &relays, all(), budget);
            let delay = async {
                match kind {
                    GIFT_WRAP => None,
                    _ => Some(stats::delay(q, &delay, all(), budget).await),
                }
            };
            let (relays, delay) = visit.both(relays, delay).await;
            Some(OfMonth {
                month,
                relays,
                delay,
            })
        }
        None => None,
    };
    Ok(Read {
        events,
        keys,
        month,
    })
}

/// `Kind 30023: long-form content`.
fn titled(of: &KindItem) -> String {
    let name = of.name.iter().map(|name| format!(": {name}"));
    format!("Kind {}{}", of.kind_min, name.collect::<String>())
}

/// What the kind is, in short facts under the title.
fn facts(context: &Context, of: &KindItem) -> Vec<Html> {
    #[derive(Template)]
    #[template(
        source = r#"family {% if let Some(href) = href %}<a href="{{ href }}">{{ family }}</a>{% else %}{{ family }}{% endif %}"#,
        ext = "html"
    )]
    struct OfFamily {
        family: &'static str,
        href: Option<String>,
    }
    let family = of.family;
    let class = of.class.and_then(|class| match class {
        // what a reader takes for granted
        KindClass::Regular => None,
        KindClass::Replaceable => Some("a newer one of its author replaces it"),
        KindClass::Ephemeral => Some("relays need not store it"),
        KindClass::Addressable => Some("a newer one of its author with the same name replaces it"),
    });
    let kept = match of.level {
        Level::Full => Some("kept whole here"),
        Level::Lean => Some("kept here without its content"),
        Level::Meta => Some("kept here without its content and most of its tags"),
        // the notice under the title says it
        Level::Skip => None,
    };
    let no_name = "no name in the kind registry of this release";
    let mut facts = Vec::new();
    facts.extend(of.name.is_none().then(|| Html::text(no_name)));
    facts.extend(of.nip.iter().map(|nip| Html::text(&format!("NIP-{nip}"))));
    // the family of a number that nobody named says nothing
    facts.extend(of.name.as_ref().map(|_| {
        Html::of(&OfFamily {
            family: family.name(),
            href: context.to(kind_list::PATH, &format!("?family={}", family.as_str())),
        })
    }));
    facts.extend(class.into_iter().chain(kept).map(Html::text));
    facts
}

/// The class and the level of the kind in the words of the protocol and of the file, for who asks with them.
fn terms(of: &KindItem) -> Html {
    #[derive(Template)]
    #[template(
        source = "In the words of the protocol and of the configuration: {% if let Some(class) = class %}class <code>{{ class }}</code>, {% endif %}level <code>{{ level }}</code>.",
        ext = "html"
    )]
    struct Terms {
        class: Option<&'static str>,
        level: &'static str,
    }
    Html::of(&Terms {
        class: of.class.map(|class| match class {
            KindClass::Regular => "regular",
            KindClass::Replaceable => "replaceable",
            KindClass::Ephemeral => "ephemeral",
            KindClass::Addressable => "addressable",
        }),
        level: of.level.as_str(),
    })
}

/// The relays of the kind have no bounded read, so the page names their view (docs/spec/web.md#kinds).
#[derive(Template)]
#[template(
    source = r##"<span id="held">Where it is held</span>: the relays with events of the kind, by month, are in the SQL view <code>bb.relay_kind_month</code>. Its statement is under <a href="#cite">Cite, download, query</a>."##,
    ext = "html"
)]
struct Held;

fn events_by_month(doc: &StatsEventsDoc) -> Periods<'_> {
    Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: Some(&doc.coverage),
        failed: months_failed(&doc.complete),
        is_after_end: false,
        skipped: &doc.skipped_kinds,
        left_out: &[],
        none: "no event seen",
    }
}

fn shown(
    visit: &Visit,
    base: Page,
    own: &Own,
    of: &KindItem,
    read: Option<&Read>,
    mut notices: Vec<Html>,
) -> Html {
    let context = visit.context();
    let kind = of.kind_min;
    let mut page = KindPage {
        list: context.to(kind_list::PATH, ""),
        title: Title {
            kind: titled(of),
            facts: facts(context, of),
            ..Title::default()
        }
        .into(),
        notices: Vec::new(),
        tiles: None,
        charts: Vec::new(),
        denominator: None,
        has_numbers: false,
        events: context.to("/events", &format!("?kinds={kind}")),
        kind,
        page: Page {
            place: Some(Place::Kinds),
            cli: Some(format!("bigbrotr kinds --kinds {kind}")),
            method: vec![terms(of)],
            sources: vec![Source {
                json: context.json(format!("/v1/kinds?kinds={kind}")),
                ..Source::default()
            }],
            share: Some(Share {
                path: format!("/kinds/{kind}"),
                description: format!("{}, as {} sees it.", titled(of), context.installation()),
            }),
            ..base
        },
    };
    let Some(read) = read else {
        page.notices = notices;
        return Html::of(&page);
    };
    let doc = &read.events;
    let counted = Counted {
        complete: &doc.complete,
        citation: &doc.citation,
        missing: &doc.missing,
    };
    let periods = events_by_month(doc);
    notices.extend(unfinished(context, &doc.complete, &doc.missing));
    notices.extend(behind(
        &doc.complete.complete_to,
        unix_ms(SystemTime::now()),
    ));
    page.page.as_of_ms = Some(counted.as_of_ms());
    page.page.method = HOW.map(fmt::said).into_iter().chain([terms(of)]).collect();
    let span = own.span(&doc.range, Period::Month);
    let Some(month) = &read.month else {
        let lead = format!("No event of kind {kind} seen");
        let (lead, why) = periods.nothing(lead, own, Some(kind), span);
        notices.push(
            Notice {
                lead,
                lines: vec![fmt::said(&why)],
                ..Notice::default()
            }
            .into(),
        );
        page.notices = notices;
        return Html::of(&page);
    };
    for (what, e) in [
        ("The keys", read.keys.as_ref().err()),
        ("The relays of the events", month.relays.as_ref().err()),
        (
            "The first live arrivals",
            month.delay.as_ref().and_then(|delay| delay.as_ref().err()),
        ),
    ] {
        notices.extend(e.map(|e| no_document(context, what, e)));
    }
    page.notices = notices;
    page.has_numbers = true;
    page.page.method.push(Html::of(&Held));
    let tiles = tiles(context, kind, read, month);
    page.page.share = Some(Share {
        path: format!("/kinds/{kind}"),
        description: described(of, read, month, context),
    });
    page.tiles = Some(
        Tiles {
            what: "The kind in four numbers",
            tiles,
        }
        .into(),
    );
    let mut items = doc.items.iter().flatten();
    let has_number = items.any(|item| item.start.starts_with(&month.month));
    let line = Denominator::of(&doc.coverage, &month.month, has_number);
    page.denominator = line.map(|line| line.line(context));
    let mut draw = |id, head, chart: Chart| {
        page.page.numbers.push(chart.numbers);
        page.charts.push(Block {
            id,
            head,
            chart: chart.figure,
        });
    };
    let one = |periods, what, unit, values| OverTime {
        periods,
        what,
        unit,
        span,
        most_days: MOST_DAYS,
        lines: vec![Line {
            kind: Some(kind),
            values,
            ..Line::default()
        }],
        is_one_whole: false,
        against: None,
        heads: Vec::new(),
    };
    let values = doc.items.iter().flatten();
    let values = values.filter_map(|item| periods.point(&item.start, item.numbers.events));
    let values = values.map(|point| point.drawn()).collect();
    let events = one(periods, "Events seen", "events", values);
    let last = counted.last_day();
    let (chart, ..) = events.draw_as("events", last, false, None);
    draw("events-by-month", "Events by month", chart);
    if let Ok(doc) = &read.keys {
        let periods = Volume::periods(doc);
        let values = doc.items.iter().flatten();
        let values = values
            .filter_map(|item| periods.point(&format!("{}-01", item.month), item.numbers.authors));
        let values: Vec<_> = values.map(|point| point.drawn()).collect();
        // a kind that the question leaves out has a tile that says so, and no month to draw
        if !values.is_empty() {
            let keys = one(periods, "Keys that signed an event", "keys", values);
            let (chart, ..) = keys.draw_as("keys", last, false, None);
            draw("keys-by-month", "Keys by month", chart);
        }
    }
    let sources = sources(context, kind, read, month, counted.as_of_ms());
    page.page.sources.splice(0..0, sources);
    Html::of(&page)
}

/// What another site shows under the address: the events and the keys of the month.
fn described(of: &KindItem, read: &Read, month: &OfMonth, context: &Context) -> String {
    let start = format!("{}-01", month.month);
    let mut events = read.events.items.iter().flatten();
    let events = events.find(|item| item.start == start);
    let events = events.map_or(0, |item| item.numbers.events);
    let keys = read.keys.as_ref().ok();
    let keys = keys.and_then(|doc| {
        let mut items = doc.items.iter().flatten();
        Some(
            items
                .find(|item| item.month == month.month)?
                .numbers
                .authors,
        )
    });
    let keys = keys.map(|n| format!(" and {} that signed one", fmt::counted(n, "key")));
    let state = events_by_month(&read.events).state_of_month(&month.month);
    format!(
        "{} of kind {} seen{} in {}{}, by {}.",
        fmt::counted(events, "event"),
        of.kind_min,
        keys.unwrap_or_default(),
        month_said(&month.month),
        state.words(),
        context.installation()
    )
}

/// The four numbers of the month, or the words in the place of one that is not there.
fn tiles(context: &Context, kind: u16, read: &Read, of: &OfMonth) -> Vec<Tile> {
    let month = &*of.month;
    let start = format!("{month}-01");
    let day = Date::parse_day(&start).map_or(0, Date::days);
    let not_there = |e: &ReadError| state::unknown(unread(e).label());
    let tile = |words: &str, state: State, value, question: &str| Tile {
        href: context.to(
            &format!("/stats/{question}"),
            &format!(
                "?kinds={kind}{}",
                if question == "events" {
                    "&period=month"
                } else {
                    ""
                }
            ),
        ),
        ..Tile::of(
            fmt::said(&format!("{words}, {}{}", month_said(month), state.words())),
            value,
        )
    };
    let change = |now: u64, then: Option<Then>, state: State| {
        // a month that runs has fewer days than the one before
        let then = then.filter(|_| !state.is_running())?;
        Some(fmt::against(now, then.value, &then.month, then.reading))
    };

    let doc = &read.events;
    let state = events_by_month(doc).state_of_month(month);
    let item = doc.items.iter().flatten().find(|item| item.start == start);
    let events = match item {
        Some(item) => Tile {
            change: change(
                item.numbers.events,
                item.against.as_ref().and_then(|against| {
                    let then = against.compared.as_ref()?;
                    let months = (&*then.start, &*item.start);
                    Some(Then {
                        value: then.numbers.events,
                        month: then_said(&then.start, None),
                        reading: reading(&doc.coverage, months, against.coverage_changed),
                    })
                }),
                state,
            ),
            ..tile(
                "Events seen",
                state,
                fmt::rounded(item.numbers.events),
                "events",
            )
        },
        None => tile(
            "Events seen",
            state,
            state::unknown("no event seen"),
            "events",
        ),
    };

    let words = "Keys that signed one";
    let keys = match &read.keys {
        Err(e) => tile(words, State::Whole, not_there(e), "author-volume"),
        Ok(doc) => {
            let periods = Volume::periods(doc);
            let state = periods.state_of_month(month);
            let mut items = doc.items.iter().flatten();
            match items.find(|item| item.month == month) {
                Some(item) => {
                    let n = &item.numbers;
                    let share = Html::of(&Share10 {
                        share: fmt::share(n.top10_share),
                    });
                    let then = item.against.as_ref().and_then(|against| {
                        let then = against.compared.as_ref()?;
                        let months = (&*then.month, &*item.month);
                        Some(Then {
                            value: then.numbers.authors,
                            month: then_said(&format!("{}-01", then.month), None),
                            reading: reading(&doc.coverage, months, against.coverage_changed),
                        })
                    });
                    Tile {
                        change: change(n.authors, then, state),
                        lines: vec![share],
                        ..tile(words, state, fmt::rounded(n.authors), "author-volume")
                    }
                }
                None => {
                    let word = state::word("items", &doc.missing).map(MissingWord::label);
                    let none = word.unwrap_or_else(|| periods.none(Some(kind), day));
                    tile(words, State::Whole, state::unknown(none), "author-volume")
                }
            }
        }
    };

    let words = "Relays seen holding one";
    let relays = match &of.relays {
        Err(e) => tile(words, State::Whole, not_there(e), "replication"),
        Ok(doc) => match doc.items.iter().flatten().next() {
            Some(item) => {
                let n = &item.numbers;
                let line = Html::of(&Median {
                    share: fmt::share(n.one_relay_share),
                });
                // its coverage is that of the kind
                let of = doc.coverage.iter().find(|of| of.month == month);
                let state = events_by_month(&read.events)
                    .state(&start, is_low(of.map(|of| of.low_coverage)));
                Tile {
                    lines: vec![line],
                    ..tile(words, state, fmt::number(n.relays_p50), "replication")
                }
            }
            None => {
                let word = state::word("items", &doc.missing).map(MissingWord::label);
                let none = if doc.left_out_kinds.contains(&kind) {
                    LEFT_OUT
                } else if doc.not_recorded.iter().any(|of| of == month) {
                    MissingWord::NotRecorded.label()
                } else {
                    word.unwrap_or("seen on no relay")
                };
                tile(words, State::Whole, state::unknown(none), "replication")
            }
        },
    };

    let words = "First live arrival";
    let delay = match &of.delay {
        None => Tile {
            href: None,
            ..tile(words, State::Whole, state::unknown(LEFT_OUT), "delay")
        },
        Some(Err(e)) => tile(words, State::Whole, not_there(e), "delay"),
        Some(Ok(doc)) => {
            let mut items = doc.items.iter().flatten();
            match items.find(|item| item.events_live > 0) {
                Some(item) => {
                    let live = fmt::counted(item.events_live, "event");
                    let line = item.p50_s.map(|_| {
                        fmt::said(&format!(
                            "after its date, for half of the {live} that came live"
                        ))
                    });
                    Tile {
                        lines: line.into_iter().collect(),
                        ..tile(words, state, of_month(item, item.p50_s), "delay")
                    }
                }
                None => {
                    let word = state::word("items", &doc.missing).map(MissingWord::label);
                    let none = state::unknown(word.unwrap_or("no live arrival"));
                    tile(words, State::Whole, none, "delay")
                }
            }
        }
    };
    vec![events, keys, relays, delay]
}

#[derive(Template)]
#[template(
    source = "{{ share }} of its events are from the 10 most active",
    ext = "html"
)]
struct Share10 {
    share: Html,
}

#[derive(Template)]
#[template(
    source = "the median; {{ share }} of them on one relay only",
    ext = "html"
)]
struct Median {
    share: Html,
}

/// The documents of the numbers, but one that has none yet: its address answers an error.
fn sources(context: &Context, kind: u16, read: &Read, of: &OfMonth, as_of_ms: i64) -> Vec<Source> {
    let source =
        |views: &[&str], json: String| Source::new(views, as_of_ms).of_list(context.json(json));
    let month = &of.month;
    let held = format!(
        "SELECT relay, events\nFROM bb.relay_kind_month(relay = '')\nWHERE kind = {kind} AND month = '{month}-01'\nORDER BY events DESC\nLIMIT 20"
    );
    let is_there = |e: Option<&ReadError>| e.is_none_or(|e| !unread(e).is_to_come());
    let delay = of.delay.as_ref();
    let documents = [
        (
            true,
            source(
                &["bb.kind_day", "bb.coverage_month"],
                format!("/v1/stats/events?period=month&kinds={kind}&compare=previous&limit=500"),
            ),
        ),
        (
            is_there(read.keys.as_ref().err()),
            source(
                &["bb.author_volume_month", "bb.coverage_month"],
                format!("/v1/stats/author-volume?kinds={kind}&compare=previous&limit=500"),
            ),
        ),
        (
            is_there(of.relays.as_ref().err()),
            source(
                &["bb.replication"],
                format!("/v1/stats/replication?kinds={kind}&month={month}"),
            ),
        ),
        (
            delay.is_some_and(|delay| is_there(delay.as_ref().err())),
            source(
                &["bb.delay_summary"],
                format!("/v1/stats/delay?kinds={kind}&month={month}"),
            ),
        ),
        (
            true,
            Source {
                sql: Some(held),
                ..Source::new(&["bb.relay_kind_month"], as_of_ms)
            },
        ),
    ];
    let documents = documents.into_iter().filter(|(is_there, _)| *is_there);
    documents.map(|(_, source)| source).collect()
}
