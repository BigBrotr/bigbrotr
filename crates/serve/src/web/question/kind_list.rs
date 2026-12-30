//! `/kinds`: the kinds with an event in the last closed month, the one with the most events first (docs/spec/web.md#kinds).
//! Each row is an item of `bigbrotr.stats.events/1`, with what the registry says of the kind, its keys and its months.

use std::collections::BTreeMap;
use std::time::SystemTime;

use askama::Template;
use axum::extract::RawQuery;
use bigbrotr_core::doc::{
    AuthorVolumeDoc, By, Compare, EventsPerPeriod, KindCount, KindItem, MissingWord, MonthCoverage,
    Period, StatsEventsDoc,
};
use bigbrotr_core::kinds::Family;
use bigbrotr_core::unix_ms;
use bigbrotr_core::{Kind, Level};
use bigbrotr_query::missing::{self, Part, Reason};
use bigbrotr_query::stats::{
    self, AuthorVolumeAsk, EventsAsk, GroupsAsk, Paging, Range, Since, Sort, When,
};
use bigbrotr_query::{KindsAsk, ReadError};

use super::author_volume::Volume;
use super::count::{Denominator, against, kind_said};
use super::own::{Own, month_of};
use super::periods::{Periods, months_failed};
use super::table::{Cell, Head, Table};
use super::{Counted, INDEX, behind, no_document, not_yet, unread};
use crate::http::Problem;
use crate::http::params::{self, Params};
use crate::web::address::Address;
use crate::web::blocks::{Choice, Choices, Notice, Pager, Source, Title};
use crate::web::chart::{Axis, Frame, Plot, Series, Sparklines, Tables, Value, sparklines};
use crate::web::fmt::{self, DAY_MS};
use crate::web::head::{Share, Visit};
use crate::web::home::{all, month_before, month_said};
use crate::web::html::Html;
use crate::web::page::{Page, Place};
use crate::web::state;

pub(super) const PATH: &str = "/kinds";
/// The rows of a page: a document has the months of all of them, and so many small lines with their numbers have room
/// (docs/spec/web.md#speed).
const ROWS: u16 = 35;
/// The months of a small line before the month of the rows.
const BEFORE: i64 = 12;

const HOW: [&str; 4] = [
    "An event counts once, however many relays had it, in the month that its author wrote in it (created_at).",
    "Keys: the keys with an event of the kind in the month. One person can hold many keys. The kinds that one-time keys \
     sign are left out: each of their events has a key of its own.",
    "The name, the NIP and the family of a kind are those of the kind registry of this release. A number that it does not \
     hold has no name.",
    "Kept here: how much of an event of the kind this installation stores now. A kind that it does not collect has no row.",
];

/// The documents of the page.
struct Read {
    /// `2026-11`.
    month: String,
    of_month: StatsEventsDoc,
    /// `None`: the month has no kind.
    of_kinds: Option<OfKinds>,
}

/// More of the kinds of the page.
struct OfKinds {
    /// The months before that of the rows.
    before: Result<StatsEventsDoc, ReadError>,
    keys: Result<AuthorVolumeDoc, ReadError>,
    /// What each kind is, and its level here.
    registry: Vec<KindItem>,
}

#[derive(Template)]
#[template(path = "kinds.html")]
struct Kinds {
    page: Page,
    /// The catalogue, where this serve has it.
    index: Option<String>,
    title: Html,
    families: Html,
    notices: Vec<Html>,
    head: String,
    table: Option<Html>,
    denominator: Option<Html>,
    pager: Option<Html>,
}

/// `GET /kinds`.
pub(super) async fn kinds(
    visit: Visit,
    RawQuery(query): RawQuery,
    tables: Tables,
    mut p: Params,
) -> Result<Html, Problem> {
    let families: Vec<Family> = p.list("family", params::word);
    p.one("tables", params::word::<String>);
    let page = p.page();
    p.done()?;
    let own = Own {
        path: PATH,
        address: Address::of(&params::pairs(query.as_deref().unwrap_or_default())?),
        today: unix_ms(SystemTime::now()).div_euclid(DAY_MS),
        page,
    };
    let base = Page {
        tables,
        ..visit.page("Kinds")
    };
    let not_yet = match read(&visit, &own, &families).await {
        Ok(Some(read)) => Ok(read),
        Ok(None) => {
            let text = "no month of the record has ended".to_owned();
            let why = Reason { text, fix: None };
            Err(state::block(NUMBERS, MissingWord::NotYet, &why))
        }
        Err(ReadError::NoStatistics(first)) => Err(not_yet(NUMBERS, &first)),
        Err(e) => return Err(e.into()),
    };
    let read = match not_yet {
        Ok(read) => Ok(read),
        Err(why) => Err((why, so_far(&visit, &own, &families).await?)),
    };
    let mut silent = None;
    if let Ok(read) = &read
        && let Some(word) = state::word("items", &read.of_month.missing)
    {
        let why = missing::reason(word, Part::Record, &visit.query().collection().await?);
        silent = Some(state::block(NUMBERS, word, &why));
    }
    Ok(shown(&visit, base, &own, &families, read, silent))
}

/// What the page has, in the sentence that says why it has none.
const NUMBERS: &str = "The events of each kind by month";

/// Before the first counted month: the largest kinds as the home has them, `None` with no event and where they have no
/// bounded read.
async fn so_far(
    visit: &Visit,
    own: &Own,
    families: &[Family],
) -> Result<Option<Table<'static>>, ReadError> {
    const fn heads(events: &'static str) -> [Head; 5] {
        [
            Head::Words("Kind"),
            Head::Words("Defined by"),
            Head::Words("Family"),
            Head::Words("Kept here"),
            Head::Number(events),
        ]
    }
    const COUNTED: [Head; 5] = heads("Events so far");
    const ABOUT: [Head; 5] = heads("Events so far, about");
    let q = visit.query();
    let every = usize::from(u16::MAX);
    let (found, heads) = match q.largest_kinds(every, visit.budget()).await {
        Ok(found) if found.is_about => (found.kinds, &ABOUT),
        Ok(found) => (found.kinds, &COUNTED),
        Err(ReadError::QueryTooBroad { .. }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let is_asked = |kind: u16| families.is_empty() || families.contains(&Kind(kind).family());
    let found = found.into_iter().filter(|of| is_asked(of.kind));
    // a question names 1,000 kinds at most, and a stranger can make more
    let found: Vec<KindCount> = found.take(usize::from(ROWS)).collect();
    // a question with no kind asks for every one
    if found.is_empty() {
        return Ok(None);
    }
    let asks = KindsAsk {
        kinds: found.iter().map(|of| of.kind).collect(),
        families: Vec::new(),
    };
    let registry = q.kinds(&asks, unix_ms(SystemTime::now()))?.items;
    let rows = found.iter().filter_map(|found| {
        let of = registry.iter().find(|of| of.kind_min == found.kind)?;
        let mut row = facts(own, of);
        row.push(Cell::from(fmt::rounded(found.count)));
        Some(row)
    });
    let rows: Vec<Vec<Cell>> = rows.collect();
    Ok((!rows.is_empty()).then_some(Table {
        what: "The largest kinds so far",
        heads,
        rows,
    }))
}

/// The first cells of the row of a kind: its name, its NIP, its family and what is kept of it here.
fn facts(own: &Own, of: &KindItem) -> Vec<Cell> {
    let family = of.family.as_str();
    let nip = of.nip.as_ref();
    vec![
        Cell::name(
            &kind_said(of.kind_min),
            Some(format!("{PATH}/{}", of.kind_min)),
        ),
        Cell::name(
            &nip.map_or("no NIP".to_owned(), |nip| format!("NIP-{nip}")),
            None,
        ),
        Cell::name(family, Some(own.to(&["cursor"], &[("family", family)]))),
        Cell::name(kept(of.level), None),
    ]
}

/// `None`: no month has ended.
async fn read(visit: &Visit, own: &Own, families: &[Family]) -> Result<Option<Read>, ReadError> {
    let (q, budget) = (visit.query(), visit.budget());
    let by_month = EventsAsk {
        range: Range::default(),
        groups: GroupsAsk {
            by: By::All,
            ..GroupsAsk::default()
        },
        sort: Sort::Start,
        period: Some(Period::Month),
        compare: None,
        as_of: None,
        without_disk: true,
    };
    // the month of the rows is that of the answer of every question
    let months = stats::events(q, &by_month, all(), budget).await?;
    let counted = months.items.iter().flatten();
    let counted = counted.map(|item| item.start.get(..7).unwrap_or(&item.start));
    let as_of = &months.citation.cut.as_of;
    let month = own.month_of_answer(as_of, counted, false);
    let Some((month, range)) = month else {
        return Ok(None);
    };
    let of_month = EventsAsk {
        range,
        groups: GroupsAsk {
            by: By::Kind,
            kinds: Vec::new(),
            families: families.to_vec(),
        },
        sort: Sort::Events,
        compare: Some(Compare::Previous),
        ..by_month.clone()
    };
    let paging = Paging {
        limit: own.limit(ROWS),
        after: own.page.after(),
    };
    let of_month = stats::events(q, &of_month, paging, budget).await?;
    let kinds: Vec<u16> = items(&of_month)
        .filter_map(|item| item.group.kind)
        .collect();
    // a question with no kind asks for every one
    if kinds.is_empty() {
        return Ok(Some(Read {
            month,
            of_month,
            of_kinds: None,
        }));
    }
    let groups = GroupsAsk {
        by: By::Kind,
        kinds: kinds.clone(),
        families: Vec::new(),
    };
    let before = EventsAsk {
        range: before(&month).unwrap_or_default(),
        groups: groups.clone(),
        ..by_month
    };
    let keys = AuthorVolumeAsk {
        range,
        groups,
        sort: Sort::Events,
        compare: None,
        as_of: None,
    };
    let before = stats::events(q, &before, all(), budget);
    let keys = stats::author_volume(q, &keys, all(), budget);
    let (before, keys) = visit.both(before, keys).await;
    let asks = KindsAsk {
        kinds,
        families: Vec::new(),
    };
    let registry = q.kinds(&asks, unix_ms(SystemTime::now()))?.items;
    Ok(Some(Read {
        month,
        of_month,
        of_kinds: Some(OfKinds {
            before,
            keys,
            registry,
        }),
    }))
}

fn items(doc: &StatsEventsDoc) -> impl Iterator<Item = &EventsPerPeriod> {
    doc.items.iter().flatten()
}

/// The first and the last of the months before `month`.
fn before_of(month: &str) -> Option<(String, String)> {
    let first = fmt::first_of(month)?;
    let of = |back| month_of(month_before(first, back));
    Some((of(BEFORE), of(1)))
}

fn before(month: &str) -> Option<Range> {
    let (from, to) = before_of(month)?;
    Some(Range {
        since: Since::At(When::parse(&from).ok()?),
        until: Some(When::parse(&to).ok()?),
    })
}

/// How much of an event of a kind is stored here.
pub(super) fn kept(level: Level) -> &'static str {
    match level {
        Level::Full => "full",
        Level::Lean => "lean: content not kept",
        Level::Meta => "meta: content and most tags not kept",
        Level::Skip => "skip: not collected",
    }
}

fn shown(
    visit: &Visit,
    base: Page,
    own: &Own,
    families: &[Family],
    read: Result<Read, (Html, Option<Table<'static>>)>,
    silent: Option<Html>,
) -> Html {
    let context = visit.context();
    let mut page = Kinds {
        index: context.to(INDEX, ""),
        title: Title {
            kind: "Kinds".to_owned(),
            ..Title::default()
        }
        .into(),
        families: choices(own, families).into(),
        notices: Vec::new(),
        head: "The kinds".to_owned(),
        table: None,
        denominator: None,
        pager: None,
        page: Page {
            place: Some(Place::Statistics),
            ..base
        },
    };
    let read = match read {
        Ok(read) => read,
        Err((notice, so_far)) => {
            page.notices.push(notice);
            page.head = "The largest kinds so far".to_owned();
            if so_far.is_some() {
                let now_ms = unix_ms(SystemTime::now());
                page.page.as_of_ms = Some(now_ms);
                page.page.sources = vec![Source::new(&["bb.event"], now_ms)];
            }
            page.table = so_far.map(Html::from);
            return Html::of(&page);
        }
    };
    let doc = &read.of_month;
    let counted = Counted {
        complete: &doc.complete,
        citation: &doc.citation,
        missing: &doc.missing,
    };
    let periods = Periods {
        period: Period::Month,
        as_of: &doc.citation.cut.as_of,
        coverage: Some(&doc.coverage),
        failed: months_failed(&doc.complete),
        is_after_end: false,
        skipped: &[],
        left_out: &[],
        none: "no event seen",
    };
    let month = month_said(&read.month);
    let state = periods.state_of_month(&read.month).words();
    page.head = format!("The kinds of {month}{state}");
    page.notices
        .extend(super::unfinished(context, &doc.complete, &doc.missing));
    page.notices.extend(behind(
        &doc.complete.complete_to,
        unix_ms(SystemTime::now()),
    ));
    if doc.items.as_ref().is_some_and(Vec::is_empty) {
        let of = match families {
            [] => String::new(),
            _ => " of the family".to_owned(),
        };
        page.notices.push(
            Notice {
                lead: format!("No event of a kind{of} seen in {month}"),
                ..Notice::default()
            }
            .into(),
        );
    }
    page.notices.extend(silent);
    if let Some(of) = &read.of_kinds {
        for (what, e) in [
            ("The months before", of.before.as_ref().err()),
            ("The keys of the kinds", of.keys.as_ref().err()),
        ] {
            page.notices.extend(e.map(|e| no_document(what, e)));
        }
        let lines = lines(&read, of, &periods);
        page.page.numbers.push(lines.numbers.clone());
        page.table = Some(table(own, &read, of, &lines).into());
        let has_number = items(doc).next().is_some();
        let line = Denominator::of(&doc.coverage, &read.month, has_number);
        page.denominator = line.map(|line| line.line(context));
        let next = doc.page.next.as_deref();
        let first = own.page.after().map(|_| own.to(&["cursor"], &[]));
        page.pager = (next.is_some() || first.is_some()).then(|| {
            Pager {
                rows: items(doc).count(),
                first,
                next: next.map(|next| own.to(&[], &[("cursor", next)])),
            }
            .into()
        });
    }
    page.page.as_of_ms = Some(counted.as_of_ms());
    page.page.method = HOW.map(fmt::said).into();
    page.page.sources = sources(visit, (own, families), &read, counted.as_of_ms());
    // the last part of the line is the command that repeats it
    let command = doc.citation.cite.rsplit_once(" · ");
    page.page.cli = command.map(|(_, command)| command.to_owned());
    page.page.share = Some(Share {
        path: PATH.to_owned(),
        description: format!(
            "The kinds of the Nostr events of {month} that {} saw, with the events and the keys of each.",
            context.installation()
        ),
    });
    Html::of(&page)
}

/// The families of kinds.
fn choices(own: &Own, families: &[Family]) -> Choices {
    let to = |family: &str| own.to(&["cursor"], &[("family", family)]);
    let every = Choice {
        text: "every family".to_owned(),
        href: to(""),
        is_here: families.is_empty(),
    };
    let of = Family::ALL.into_iter().map(|family| Choice {
        text: family.as_str().to_owned(),
        href: to(family.as_str()),
        is_here: families.contains(&family),
    });
    Choices {
        groups: vec![("Family of kinds", [every].into_iter().chain(of).collect())],
    }
}

/// The small line of each row, up to the month of the rows.
fn lines(read: &Read, of: &OfKinds, periods: &Periods<'_>) -> Sparklines {
    let before = of.before.as_ref().ok();
    let of = [before, Some(&read.of_month)].into_iter().flatten();
    let coverage: Vec<MonthCoverage> = of
        .clone()
        .flat_map(|doc| doc.coverage.iter().cloned())
        .collect();
    let periods = Periods {
        coverage: Some(&coverage),
        ..*periods
    };
    let mut events: BTreeMap<(u16, i64), Value> = BTreeMap::new();
    for item in of.flat_map(items) {
        let point = periods.point(&item.start, item.numbers.events);
        if let (Some(kind), Some(point)) = (item.group.kind, point) {
            let (start, value) = point.drawn();
            events.insert((kind, start), value);
        }
    }
    let last = fmt::first_of(&read.month).unwrap_or_default();
    let none = if before.is_some() {
        "no event seen"
    } else {
        MissingWord::NotRead.label()
    };
    let kinds: Vec<(u16, String)> = items(&read.of_month)
        .filter_map(|item| item.group.kind)
        .map(|kind| (kind, kind_said(kind)))
        .collect();
    let series: Vec<Series<'_>> = kinds
        .iter()
        .map(|(kind, name)| Series {
            name,
            values: (0..=BEFORE)
                .rev()
                .map(|back| {
                    let own = events.get(&(*kind, month_before(last, back)));
                    own.cloned().unwrap_or(Value::None(none))
                })
                .collect(),
        })
        .collect();
    let (year, month, _) = fmt::civil(month_before(last, BEFORE));
    let frame = Frame {
        id: "months",
        what: "Events seen by month",
        is_narrow: true,
    };
    let plot = Plot {
        x: Axis::Months { year, month },
        period: "Month",
        unit: "events",
    };
    sparklines(&frame, &plot, &series)
}

/// The rows of the page.
fn table(own: &Own, read: &Read, of: &OfKinds, lines: &Sparklines) -> Table<'static> {
    const HEADS: [Head; 8] = [
        Head::Words("Kind"),
        Head::Words("Defined by"),
        Head::Words("Family"),
        Head::Words("Kept here"),
        Head::Number("Events"),
        Head::Number("On the month before"),
        Head::Number("Keys"),
        Head::Words("13 months"),
    ];
    let keys = |kind: u16| match &of.keys {
        Ok(doc) => {
            let mut items = doc.items.iter().flatten();
            let item = items.find(|item| item.group.kind == Some(kind));
            item.map_or_else(
                || {
                    let start = fmt::first_of(&read.month).unwrap_or_default();
                    let word = state::word("items", &doc.missing);
                    let none = Volume::periods(doc).none(Some(kind), start);
                    state::unknown(word.map_or(none, MissingWord::label))
                },
                |item| fmt::number(item.numbers.authors),
            )
        }
        Err(e) => state::unknown(unread(e).label()),
    };
    let row = |(item, line): (&EventsPerPeriod, &Html)| -> Option<Vec<Cell>> {
        let kind = item.group.kind?;
        let of = of.registry.iter().find(|of| of.kind_min == kind)?;
        let change = against(item.against.as_ref(), |_| String::new()).pop();
        let mut row = facts(own, of);
        row.extend([
            Cell::from(fmt::number(item.numbers.events)),
            Cell::from(fmt::said(&change.unwrap_or_default())),
            Cell::from(keys(kind)),
            Cell::from(line.clone()),
        ]);
        Some(row)
    };
    Table {
        what: "The kinds and what was seen of each",
        heads: &HEADS,
        rows: items(&read.of_month)
            .zip(&lines.lines)
            .filter_map(row)
            .collect(),
    }
}

/// The documents of the page.
fn sources(
    visit: &Visit,
    (own, families): (&Own, &[Family]),
    read: &Read,
    as_of_ms: i64,
) -> Vec<Source> {
    let context = visit.context();
    let kinds: Vec<String> = items(&read.of_month)
        .filter_map(|item| Some(item.group.kind?.to_string()))
        .collect();
    let kinds = kinds.join(",");
    let month = &*read.month;
    let source =
        |views: &[&str], json: String| Source::new(views, as_of_ms).of_list(context.json(json));
    let rows = own.address.to(
        "/v1/stats/events",
        &["tables", "limit"],
        &[
            ("period", "month"),
            ("month", month),
            ("sort", "events"),
            ("compare", "previous"),
            ("limit", &own.limit(ROWS).to_string()),
        ],
    );
    let views = ["bb.kind_day", "bb.coverage_month"];
    let of = if families.is_empty() {
        String::new()
    } else {
        let families: Vec<&str> = families.iter().map(|family| family.as_str()).collect();
        format!(" AND family IN ('{}')", families.join("', '"))
    };
    let sql = format!(
        "SELECT kind, sum(events) AS events\nFROM bb.kind_day\nWHERE toStartOfMonth(day) = '{month}-01'{of}\nGROUP BY kind\nORDER BY events DESC, kind"
    );
    let mut sources = vec![Source {
        sql: Some(sql),
        ..source(&views, rows)
    }];
    if kinds.is_empty() {
        return sources;
    }
    if let Some((from, to)) = before_of(month) {
        sources.push(source(
            &views,
            format!(
                "/v1/stats/events?period=month&since={from}&until={to}&kinds={kinds}&limit=500"
            ),
        ));
    }
    // the address of a document that has no number yet answers an error
    let keys = read.of_kinds.as_ref().and_then(|of| of.keys.as_ref().err());
    if keys.is_none_or(|e| !unread(e).is_to_come()) {
        sources.push(source(
            &["bb.author_volume_month", "bb.coverage_month"],
            format!("/v1/stats/author-volume?month={month}&kinds={kinds}&limit=500"),
        ));
    }
    sources.push(Source {
        json: context.json(format!("/v1/kinds?kinds={kinds}")),
        ..Source::default()
    });
    sources
}
