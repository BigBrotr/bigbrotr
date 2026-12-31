//! The list of the events of a filter (docs/spec/web.md#events): `/events?kinds=1`. Its parameters are those of
//! `/v1/events`, so the address of the page is the filter.

use std::sync::Arc;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use bigbrotr_core::doc::{
    Behind, CollectionRole, CollectionScope, EventBody, EventItem, EventsDoc, Marks, MissingWord,
    ProblemDoc, ProblemField, ProblemType, SearchSurface, quoted, thousands, without_tags,
};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::time::{created, created_day};
use bigbrotr_core::url::escape;
use bigbrotr_core::{EventId, Kind, shell_word};
use bigbrotr_query::filter::DEFAULT_LIMIT;
use bigbrotr_query::missing::Part;
use bigbrotr_query::resolve::is_secret;
use bigbrotr_query::search::SearchNow;
use bigbrotr_query::{Budget, EventSort, Filter, Newest, NoSearch, Query, ReadError, Wait};

use super::address::Address;
use super::blocks::{Add, Field, Notice, Source, Title, Tone, is_for_host, without};
use super::event::{cut, level};
use super::fmt::{self, To, Whole};
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Page, Place, Reader};
use super::person::Person;
use super::state::{self, Lens};
use crate::http::api::now_ms;
use crate::http::params::{self, Asked};
use crate::http::{App, Problem};

pub(super) const PATH: &str = Place::Events.path();
const JSON: &str = "/v1/events";

/// The page sizes that the list offers.
const SIZES: [&str; 3] = ["50", "100", "500"];
/// The rows of a page that names no number: so many have their room (docs/spec/web.md#speed) whatever their texts are.
const ROWS: u16 = 50;
/// The values of one field in the line of the filter, and the asked ids that are not here; the form has them all.
const SHOWN: usize = 3;
/// The most values of one list in a statement of SQL.
const IN_SQL: usize = 20;
/// The bytes of a content that a row reads, and of those that it shows.
const READ: usize = 1_024;
const SNIPPET: usize = 200;
/// The range of `created_at` that a filter over the budget is offered.
const NARROW_S: u64 = 30 * 86_400;

/// Of a filter, no more events than this are counted for its page: "more than 10,000".
const COUNTED: u64 = 10_000;
/// The budget of each read beside the rows. A reader does not wait long for a number: after the rows its page goes on
/// for a short time (`Wait`).
const COUNT_ROWS: u64 = 10_000_000;
/// The part of the time of a request that such a read takes at most.
const COUNT_SHARE: u32 = 10;

/// `POST /events`: the form. It changes nothing, so a form of another site only opens a list, as a link does.
pub(super) async fn ask(visit: Visit, body: Bytes) -> Result<Response, Problem> {
    // bytes that are no text ask nothing
    let given = params::pairs(std::str::from_utf8(&body).unwrap_or_default())?;
    if let Some(page) = secret(&visit, &given) {
        return Ok(page);
    }
    let to = Address::of(&given).to(PATH, &[], &[]);
    Ok(Redirect::to(&to).into_response())
}

/// The answer to a filter with a secret key in it: the form without that value. No other address and no log has it.
fn secret(visit: &Visit, given: &[(String, String)]) -> Option<Response> {
    let is_secret = |(name, value): &&(String, String)| {
        name != "cursor" && (is_secret(value) || is_secret(name))
    };
    let errors: Vec<ProblemField> = given
        .iter()
        .filter(is_secret)
        .map(|(name, _)| {
            let field = if self::is_secret(name) { "" } else { name };
            ProblemField::new(
                field,
                "this looks like a secret key: never paste it anywhere".to_owned(),
            )
        })
        .collect();
    if errors.is_empty() {
        return None;
    }
    let left = given.iter().filter(|pair| !is_secret(pair)).cloned();
    let address = Address(left.collect());
    Some(super::answer(
        StatusCode::BAD_REQUEST,
        wrong(visit.at(Place::Events), &address, &errors),
    ))
}

pub(super) async fn events(
    visit: Visit,
    State(app): State<Arc<App>>,
    RawQuery(query): RawQuery,
) -> Result<Response, Problem> {
    let given = params::pairs(query.as_deref().unwrap_or_default())?;
    if let Some(page) = secret(&visit, &given) {
        return Ok(page);
    }
    let own = Address::of(&given);
    if own.0 != given {
        return Ok(Redirect::to(&own.to(PATH, &[], &[])).into_response());
    }
    let now_ms = now_ms();
    let mut asked = match Asked::of_parameters(given, now_ms) {
        Err(ReadError::InvalidFilter { errors }) => {
            let page = wrong(visit.at(Place::Events), &own, &errors);
            return Ok(super::answer(StatusCode::BAD_REQUEST, page));
        }
        asked => asked?,
    };
    if !own.has("limit") {
        asked.filter.limit = ROWS;
    }
    let (q, budget) = (visit.query(), visit.budget());
    let is_first = asked.cursor.is_none();
    let newest = Newest::AtNow(now_ms);
    let end = newest.end(&asked.filter).filter(|_| is_first);
    let few = Budget {
        max_rows_to_read: COUNT_ROWS.min(budget.max_rows_to_read),
        max_time: budget.max_time / COUNT_SHARE,
    };
    // a cursor does not say how many stand before it, and a window of arrivals has no count
    let has_total = is_first && asked.filter.sort == EventSort::CreatedAt;
    let stored = match has_total {
        true => stored(&app, &own).await,
        false => None,
    };
    let wait = Wait::of(budget);
    let rows = q.rows(
        &asked.filter,
        newest,
        asked.cursor.as_ref(),
        None,
        budget,
        &wait,
    );
    // one after the other, the count of the filter as the last one: it is the longest
    let beside = async {
        let later = match end {
            Some(end) => {
                let f = asked.filter.after(end);
                let count = wait.within(q.count_to(&f, COUNTED + 1, few)).await;
                Some((end, count))
            }
            None => None,
        };
        if !has_total || stored.is_some() && wait.goes_on().await {
            return (later, None, Ok(None));
        }
        let Some(f) = wait.filter().await else {
            return (later, None, Ok(None));
        };
        let behind = wait.within(q.behind(&f, few)).await;
        // whole days are counted with no end, so without the events that are dated later
        let after_end = match &later {
            None => Some(0),
            Some((_, Some(Ok(n)))) => Some(n.unwrap_or(0)).filter(|n| *n <= COUNTED),
            Some(_) => None,
        };
        // on the heap, as every future of a whole read
        let count = Box::pin(count(q, &f, budget, few, &wait));
        let mut count = wait.of_more(count).await.unwrap_or(Ok(None));
        // "More than 10,000" stands before the whole number is asked: that reads what arrived since the last closed day,
        // which can take longer than the page waits
        let is_whole = match &count {
            Ok(Some(Count::To(n))) => *n <= COUNTED,
            Ok(count) => count.is_some(),
            Err(_) => true,
        };
        if let Some(after_end) = after_end.filter(|_| !is_whole) {
            let days = Box::pin(q.count_days(&asked.filter, few));
            match wait.of_more(days).await.map(or_over) {
                Some(Ok(Some(n))) => count = Ok(Some(Count::OfDays(n.saturating_sub(after_end)))),
                Some(Err(e)) => count = Err(e),
                Some(Ok(None)) | None => {}
            }
        }
        (later, behind, count)
    };
    let (list, (later, behind, count)) = visit.both(rows, beside).await;
    let search = q.search_state().await?;
    let form = Form::new(&own, &asked.filter, search);
    let list = match list {
        Ok(list) => list,
        Err(
            e @ (ReadError::QueryTooBroad { .. }
            | ReadError::SearchUnavailable(_)
            | ReadError::SearchBuilding { .. }),
        ) => {
            return Ok(refusal(
                visit.at(Place::Events),
                &own,
                &asked.filter,
                form,
                &e,
            ));
        }
        // two fields that do not go together, as words with the order of arrival
        Err(ReadError::InvalidFilter { errors }) => {
            let page = wrong(visit.at(Place::Events), &own, &errors);
            return Ok(super::answer(StatusCode::BAD_REQUEST, page));
        }
        Err(e) => return Err(e.into()),
    };
    // what the counts and the recipes of this page read
    let filter = Filter {
        until: list.until,
        ..asked.filter
    };
    let is_untagged = !list.untagged_kinds.is_empty();
    let later = later.and_then(|(end, count)| Later::of(end, count, is_untagged, &own));
    let shown = list.items.as_ref().map_or(0, Vec::len).whole();
    let has_more = list.page.next.is_some();
    let (total, behind) = if !has_total || shown == 0 {
        (None, None)
    } else if has_more && let Some(events) = stored {
        (Some(Total::Stored(events)), None)
    } else {
        let count = match has_more {
            true => beside_the_rows(count),
            false => Some(Count::To(shown)),
        };
        let total = Total::of(count, shown, is_untagged);
        let not_read = Behind(Err(Some(MissingWord::OverBudget)));
        let behind = behind.and_then(|read| beside_the_rows(read.map(Some)));
        let behind = behind.unwrap_or(not_read);
        (Some(total), Some(behind.said(None)))
    };
    let here = match shown {
        0 => Some(q.collection().await?),
        _ => None,
    };
    let asked = Shown {
        own: &own,
        filter: &filter,
        is_first,
        total,
        behind,
        later,
        uncollected: here
            .as_ref()
            .and_then(|here| uncollected(visit.context(), here)),
    };
    let page = EventsPage::new(visit.at(Place::Events), &asked, form, &list);
    Ok(Html::of(&page).into_response())
}

/// What the count of a filter found.
enum Count {
    /// The matches that the index gives.
    AtMost(u64),
    /// The events, up to one more than `COUNTED`.
    To(u64),
    /// The events, all of them.
    OfDays(u64),
}

/// What a read beside the rows gives: nothing with an error, for the page has its rows. The log has the error, and a
/// refusal of the filter or of the search is that of the rows.
fn beside_the_rows<T>(read: Result<Option<T>, ReadError>) -> Option<T> {
    read.unwrap_or_else(|e| {
        Problem::of(&e);
        None
    })
}

/// What a read that is over its budget gives beside the rows: nothing.
fn or_over<T>(read: Result<Option<T>, ReadError>) -> Result<Option<T>, ReadError> {
    match read {
        Err(ReadError::QueryTooBroad { .. }) => Ok(None),
        read => read,
    }
}

/// The number of the events of `f`, the filter that the rows of a page are read with. The index gives the matches of a
/// search with no read of its events; where stored events can have lost the tag of the filter these are no bound, so the
/// events are counted. `Ok(None)`: over the budget.
async fn count(
    q: &Query,
    f: &Filter,
    budget: Budget,
    few: Budget,
    wait: &Wait,
) -> Result<Option<Count>, ReadError> {
    if f.search.is_some()
        && f.tags.is_empty()
        && let Some(most) = q.matching(budget, wait).await?
    {
        return Ok(Some(Count::AtMost(most)));
    }
    let n = or_over(q.count_to(f, COUNTED + 1, few).await)?;
    Ok(n.map(Count::To))
}

/// Whether the reader asked for some of the events: how many stand on a page is no filter.
fn is_filtered(own: &Address) -> bool {
    let of_page = |name: &str| ["limit", "cursor"].contains(&name);
    own.0.iter().any(|(name, _)| !of_page(name))
}

/// The events that the record has got, for the list with no filter: the status holds their number, so that nobody counts
/// the archive for a page.
async fn stored(app: &App, own: &Address) -> Option<u64> {
    if is_filtered(own) {
        return None;
    }
    app.installation.status().await.ok()?.stored
}

/// The number of the events of the filter, beside the rows of its first page.
enum Total {
    Is(u64),
    /// Of a filter by a tag that stored events can have lost.
    AtLeast(u64),
    MoreThan(u64),
    /// Of a search: the matches that the index gives.
    AtMost(u64),
    /// Every event that the record has got, as `status` has it.
    Stored(u64),
}

impl Total {
    /// `count`: `None` for one that did not end in the time of a page or in its budget. `shown`: the rows of the page.
    fn of(count: Option<Count>, shown: u64, is_untagged: bool) -> Total {
        match count {
            None => Total::MoreThan(shown),
            Some(Count::AtMost(most)) => Total::AtMost(most),
            Some(Count::To(n)) if n > COUNTED => Total::MoreThan(COUNTED),
            Some(Count::To(n)) if is_untagged => Total::AtLeast(n.max(shown)),
            Some(Count::To(n) | Count::OfDays(n)) => Total::Is(n.max(shown)),
        }
    }
}

/// The events of the filter that are dated after the end of the list.
struct Later {
    /// `None`: not counted in the time of a page.
    count: Option<u64>,
    /// There can be more of them than `count`.
    is_at_least: bool,
    end: Html,
    href: String,
}

impl Later {
    fn of(
        end: u64,
        count: Option<Result<Option<u64>, ReadError>>,
        is_at_least: bool,
        own: &Address,
    ) -> Option<Later> {
        let count = match count {
            Some(Ok(None | Some(0))) => return None,
            Some(Ok(count)) => count,
            None | Some(Err(ReadError::QueryTooBroad { .. })) => None,
            // the read of the rows says why there is no search
            Some(Err(ReadError::SearchUnavailable(_) | ReadError::SearchBuilding { .. })) => {
                return None;
            }
            Some(Err(e)) => beside_the_rows(Err(e)),
        };
        let since = end.saturating_add(1).to_string();
        let until = u64::MAX.to_string();
        Some(Later {
            count,
            is_at_least,
            end: fmt::created_at(end),
            href: own.to(PATH, &[], &[("since", &since), ("until", &until)]),
        })
    }

    fn words(&self) -> String {
        let least = if self.is_at_least { "At least " } else { "" };
        match self.count {
            None => "Events can be".to_owned(),
            Some(1) => format!("{least}1 event is"),
            Some(n) if n > COUNTED => format!("More than {} events are", thousands(COUNTED)),
            Some(n) => format!("{least}{} events are", thousands(n)),
        }
    }

    fn link(&self) -> &'static str {
        match self.count {
            Some(1) => "show it",
            _ => "show them",
        }
    }
}

/// The filter as one line, and as the form that asks it again. A new list starts at its first page, so the cursor is no
/// field.
struct Form {
    line: Vec<Html>,
    fields: Vec<Html>,
    is_by_arrival: bool,
    is_open: bool,
}

/// The fields that every form has, each with its label, an example and whether it takes two columns.
const FIELDS: [(&str, &str, &str, bool); 10] = [
    (
        "search",
        "With the words",
        "bitcoin, or \"an exact phrase\"",
        true,
    ),
    ("ids", "By id", "hex, note1, nevent1", false),
    (
        "coordinates",
        "By coordinate",
        "naddr1, kind:pubkey:d",
        false,
    ),
    ("authors", "By author", "hex, npub1, nprofile1", true),
    ("kinds", "Of kind", "1, 30023", false),
    ("#t", "With tag value", "one value", false),
    ("since", "Created from", "2026-11-01, 30d, seconds", false),
    ("until", "Created until", "2026-11-30, seconds", false),
    ("relay", "Seen on relay", "wss://…", false),
    ("limit", "Rows per page", "50, max 500", false),
];

/// The label of a field that a form has only while the filter has it.
fn label(name: &str) -> &'static str {
    match name {
        "month" => "Created in month",
        "arrived_since" => "Arrived from",
        "arrived_until" => "Arrived until",
        _ => "With tag value",
    }
}

impl Form {
    fn new(address: &Address, filter: &Filter, search: SearchNow) -> Form {
        Form {
            line: line(address, filter),
            ..Form::written(address, Some(search))
        }
    }

    /// The form with what `address` holds, read or not. `search`: what a search finds now; `None`: not asked.
    fn written(address: &Address, search: Option<SearchNow>) -> Form {
        let mut fields: Vec<Html> = Vec::new();
        let mut add = |name: &str, label, hint, is_wide| {
            // A coordinate and a value of a tag can hold a comma, so each has an input of its own.
            let is_list = matches!(name, "ids" | "authors" | "kinds");
            let mut values: Vec<String> = address.values(name).map(str::to_owned).collect();
            if is_list || values.is_empty() {
                values = vec![values.join(",").replace(',', ", ")];
            }
            for (at, value) in values.into_iter().enumerate() {
                let field = Field {
                    id: match at {
                        0 => format!("f-{name}"),
                        at => format!("f-{name}-{at}"),
                    },
                    name: name.to_owned(),
                    label,
                    value,
                    hint,
                    is_wide,
                    note: search.filter(|_| name == "search").and_then(note),
                };
                fields.push(field.into());
            }
        };
        for (name, label, hint, is_wide) in FIELDS {
            add(name, label, hint, is_wide);
        }
        let mut others: Vec<&str> = Vec::new();
        for (name, _) in &address.0 {
            let is_there = FIELDS.iter().any(|(field, ..)| field == name)
                || matches!(name.as_str(), "sort" | "cursor");
            if !is_there && is_field(name) && !others.contains(&name.as_str()) {
                others.push(name);
            }
        }
        for name in others {
            add(name, label(name), "", false);
        }
        let is_by_arrival = address.values("sort").any(|sort| sort == "arrived_ms");
        Form {
            line: Vec::new(),
            fields,
            is_by_arrival,
            is_open: false,
        }
    }
}

/// Whether a filter has the field `name`.
fn is_field(name: &str) -> bool {
    let is_tag = name
        .strip_prefix('#')
        .is_some_and(|letter| matches!(letter.as_bytes(), [b] if b.is_ascii_alphabetic()));
    is_tag
        || FIELDS.iter().any(|(field, ..)| *field == name)
        || matches!(
            name,
            "month" | "arrived_since" | "arrived_until" | "sort" | "cursor"
        )
}

/// The state of the index beside the field of the words, when a search finds nothing now.
fn note(search: SearchNow) -> Option<Html> {
    match search.surface {
        SearchSurface::Ready => None,
        SearchSurface::Building => Some(state::unknown(&format!(
            "text index building ({} %), the newest months first: a search reads the months that are ready",
            search.progress.unwrap_or_default()
        ))),
        SearchSurface::Disabled => Some(state::lens(Lens::Off, "search off on this installation")),
    }
}

/// `authors npub1wj67tmnqhygm…q7gemf6 · kinds 1, 30023 · created from 2026-11-01 00:00:00 UTC`.
fn line(address: &Address, filter: &Filter) -> Vec<Html> {
    #[derive(Template)]
    #[template(
        source = r#"<span{% if is_short %} class="nowrap"{% endif %}>{{ name }} <span class="d">{{ values }}</span></span>"#,
        ext = "html"
    )]
    struct Part<'a> {
        name: &'a str,
        values: String,
        is_short: bool,
    }
    #[derive(Template)]
    #[template(
        source = r#"<span class="nowrap" title="{{ name }} {{ written }}">{{ words }} {{ at }}</span>"#,
        ext = "html"
    )]
    struct Bound<'a> {
        name: &'a str,
        words: &'static str,
        at: Html,
        written: String,
    }
    let mut parts = Vec::new();
    let mut list = |name: &str, values: Vec<String>| {
        if values.is_empty() {
            return;
        }
        let more = values.len().saturating_sub(SHOWN);
        let shown = values.iter().take(SHOWN).map(|value| short(value));
        let mut values = shown.collect::<Vec<_>>().join(", ");
        if more > 0 {
            values.push_str(&format!(" and {} more", fmt::count(more.whole())));
        }
        parts.push(Html::of(&Part {
            name,
            is_short: values.chars().count() <= 32,
            values,
        }));
    };
    let hexes = |ids: &mut dyn Iterator<Item = [u8; 32]>| -> Vec<String> {
        ids.map(|id| fmt::cut_id(&hex(id))).collect()
    };
    list("ids", hexes(&mut filter.ids.iter().map(|id| id.0)));
    let coordinates = filter.coordinates.iter().cloned().map(Input::Address);
    list(
        "coordinates",
        coordinates.map(|c| nip19::encode(&c)).collect(),
    );
    let authors = filter.authors.iter();
    list(
        "authors",
        authors
            .filter_map(|key| Some(Person::of(&hex(key.0), None)?.short()))
            .collect(),
    );
    list("kinds", filter.kinds.iter().map(u16::to_string).collect());
    for (letter, values) in &filter.tags {
        list(&format!("tag {letter}"), values.clone());
    }
    list(
        "seen on relay",
        filter.relay.iter().map(|url| url.shown()).collect(),
    );
    list("with the words", filter.search.iter().cloned().collect());
    let bounds = [
        ("since", "created from", filter.since.map(fmt::created_at)),
        ("until", "created until", filter.until.map(fmt::created_at)),
        (
            "arrived_since",
            "arrived from",
            filter.arrived_since.map(arrived),
        ),
        (
            "arrived_until",
            "arrived until",
            filter.arrived_until.map(arrived),
        ),
    ];
    for (name, words, at) in bounds {
        // `now` and a month have no text of their own
        let written = address.values(name).next().unwrap_or_default().to_owned();
        parts.extend(at.map(|at| {
            Html::of(&Bound {
                name,
                words,
                at,
                written,
            })
        }));
    }
    if address.has("limit") {
        parts.push(Html::of(&Part {
            name: "rows per page",
            is_short: true,
            values: filter.limit.to_string(),
        }));
    }
    if filter.sort == EventSort::ArrivedMs {
        parts.push(Html::text("in the order of arrival"));
    }
    parts
}

fn arrived(ms: u64) -> Html {
    fmt::instant(i64::try_from(ms).unwrap_or(i64::MAX), To::Second)
}

fn hex(id: [u8; 32]) -> String {
    nip19::encode(&Input::Hex(EventId(id)))
}

/// A value of a stranger in one line.
fn short(value: &str) -> String {
    match cut(value, 64) {
        Some(head) => format!("{}…", fmt::visible(head)),
        None => fmt::visible(value),
    }
}

/// One event of the list.
struct Row {
    id: String,
    created_at: String,
    /// Only on a list by arrival.
    arrived: Option<String>,
    kind: u16,
    kind_name: &'static str,
    /// The page of the kind, where the pages have one.
    kind_path: Option<String>,
    author: Option<Person>,
    content: Content,
    level: &'static str,
    marks: Vec<&'static str>,
}

/// The content in its row.
pub(super) enum Content {
    Text(String),
    /// No text: why.
    Not(&'static str),
}

/// The content of `event` in one line of `most` bytes; `marks`: what is known of it.
pub(super) fn content(event: &EventBody, marks: Option<&Marks>, most: usize) -> Content {
    let is_encrypted = Kind(event.kind).is_encrypted();
    match &event.content {
        _ if is_encrypted => Content::Not("encrypted"),
        None if marks.is_some_and(|marks| marks.deletion_requested == Some(true)) => {
            Content::Not("content not kept: the author asked to delete this event")
        }
        None => Content::Not("content not kept"),
        Some(text) => {
            let head = cut(text, READ).unwrap_or(text);
            let lines = head.lines().map(|line| {
                let words: Vec<&str> = line.split_whitespace().collect();
                words.join(" ")
            });
            let text: Vec<String> = lines.filter(|line| !line.is_empty()).collect();
            let text = text.join(" · ");
            match cut(&text, most) {
                _ if text.is_empty() => Content::Not("empty"),
                Some(head) => Content::Text(fmt::first_bytes(&format!("{head}…"), 2 * most)),
                None => Content::Text(fmt::first_bytes(&text, 2 * most)),
            }
        }
    }
}

/// The marks that the event has.
pub(super) fn marks(marks: &Marks) -> Vec<&'static str> {
    let given = [
        ("deletion requested", marks.deletion_requested == Some(true)),
        ("vanish requested", marks.vanish_requested == Some(true)),
        ("expired", marks.expired == Some(true)),
        ("replaced", marks.replaced),
    ];
    let given = given.into_iter().filter(|(_, is_given)| *is_given);
    given.map(|(name, _)| name).collect()
}

/// The rows of a list, with the columns that its filter leaves open.
#[derive(Template)]
#[template(path = "events-table.html")]
struct Table {
    rows: Vec<Row>,
    is_by_arrival: bool,
    has_kind: bool,
    has_author: bool,
    /// The rows have more than one level.
    has_level: bool,
}

impl Table {
    fn new(context: &Context, items: &[EventItem]) -> Table {
        let mut levels = items.iter().map(|item| item.level);
        let first = levels.next();
        Table {
            rows: items.iter().map(|item| row(context, item)).collect(),
            is_by_arrival: false,
            has_kind: true,
            has_author: false,
            has_level: levels.any(|level| Some(level) != first),
        }
    }
}

/// The table of the events of one author.
pub(super) fn latest(context: &Context, items: &[EventItem]) -> Html {
    Html::of(&Table::new(context, items))
}

fn row(context: &Context, item: &EventItem) -> Row {
    let kind = Kind(item.event.kind);
    Row {
        id: item.event.id.clone(),
        created_at: created(item.event.created_at),
        arrived: item.arrived_ms.map(|ms| fmt::moment(ms, To::Milli)),
        kind: kind.0,
        kind_name: kind.name(),
        kind_path: context.kind(kind.0),
        author: Person::of(&item.event.pubkey, None),
        content: content(&item.event, Some(&item.marks), SNIPPET),
        level: level(item.level),
        marks: marks(&item.marks),
    }
}

/// What the reader asked, and what stands beside the rows.
struct Shown<'a> {
    /// The parameters of the reader.
    own: &'a Address,
    /// Its filter, with the end that the list has.
    filter: &'a Filter,
    is_first: bool,
    total: Option<Total>,
    /// How complete `total` is, in the words of a count.
    behind: Option<String>,
    later: Option<Later>,
    /// Why an empty list says nothing of the network.
    uncollected: Option<Html>,
}

/// In an installation that reads no relay, no event comes: an empty list is not the absence of one.
fn uncollected(context: &Context, here: &CollectionScope) -> Option<Html> {
    let word = MissingWord::NotCollected;
    let collects = here.roles.contains(&CollectionRole::Collect);
    let why = context.why(word, Part::Record, here);
    (!collects).then(|| state::block(Some("Events"), word, &why))
}

/// The page of a list.
#[derive(Template)]
#[template(path = "events.html")]
struct EventsPage<'a> {
    page: Page,
    title: Html,
    form: Form,
    notices: Vec<Html>,
    /// The number of rows; `None`: nothing can be known of the filter, so there is no list.
    rows: Option<usize>,
    /// The most rows of a page.
    limit: usize,
    table: Html,
    list: &'a EventsDoc,
    total: &'a Option<Total>,
    behind: Option<&'a str>,
    later: &'a Option<Later>,
    uncollected: &'a Option<Html>,
    /// The asked ids and coordinates with no stored event.
    not_found: Vec<String>,
    /// Those of an event that needs a token.
    restricted: Vec<String>,
    /// The exact count, for a number that is a bound.
    count_json: Option<String>,
    is_first: bool,
    is_filtered: bool,
    is_search: bool,
    first: String,
    sizes: Vec<(&'static str, String)>,
    next: Option<String>,
    /// The end of the data on a list by arrival: `next` is where the new events come.
    is_at_end: bool,
}

impl<'a> EventsPage<'a> {
    /// The page over `base`, the frame of its reader.
    fn new(base: Page, asked: &'a Shown<'a>, form: Form, list: &'a EventsDoc) -> EventsPage<'a> {
        let Shown {
            own,
            filter,
            is_first,
            total,
            behind,
            later,
            uncollected,
        } = asked;
        let json = base.context.json(json_of(own, filter));
        let is_by_arrival = form.is_by_arrival;
        let cursor = own.values("cursor").next();
        let next = list.page.next.as_deref();
        let items = list.items.as_ref();
        let is_empty = items.is_some_and(Vec::is_empty);
        let as_of_ms = list.page.as_of_ms;
        let is_bound = matches!(total, Some(Total::MoreThan(_) | Total::AtMost(_)));
        // a count has no end of its own
        let until = list
            .until
            .filter(|_| !own.has("month"))
            .map(|t| t.to_string());
        let since = list
            .searched_from
            .filter(|_| !own.has("month"))
            .map(|t| t.to_string());
        let ends = [("since", since), ("until", until)];
        let ends = ends
            .iter()
            .filter_map(|(name, at)| Some((*name, at.as_deref()?)));
        let without = ["cursor", "sort", "limit"];
        let count = own.to("/v1/events/count", &without, &ends.collect::<Vec<_>>());
        EventsPage {
            title: title(Some(filter.sort)),
            notices: [untagged(list), skipped(list), restricted(list)]
                .into_iter()
                .flatten()
                .collect(),
            rows: items.map(Vec::len),
            limit: usize::from(filter.limit),
            table: Html::of(&Table {
                is_by_arrival,
                has_kind: filter.kinds.len() != 1,
                has_author: filter.authors.len() != 1,
                ..Table::new(&base.context, items.map_or(&[], Vec::as_slice))
            }),
            not_found: list.not_found.iter().flatten().cloned().collect(),
            restricted: list.restricted.iter().flatten().cloned().collect(),
            count_json: base.context.json(count).filter(|_| is_bound),
            is_first: *is_first,
            is_filtered: is_filtered(own),
            is_search: filter.search.is_some(),
            first: own.to(PATH, &["cursor"], &[]),
            sizes: SIZES
                .map(|n| (n, own.to(PATH, &["cursor"], &[("limit", n)])))
                .to_vec(),
            next: next.map(|next| own.to(PATH, &[], &[("cursor", next)])),
            is_at_end: is_by_arrival && is_empty && next.is_some() && next == cursor,
            page: Page {
                sources: vec![Source {
                    json: json.clone(),
                    sql: sql(filter),
                    ..Source::new(&[view(filter)], as_of_ms)
                }],
                ..page(base, own, filter, as_of_ms, json)
            },
            form,
            list,
            total,
            behind: behind.as_deref(),
            later,
            uncollected,
        }
    }

    /// The number of the events of the filter. A 0 is not known of kinds that the list leaves out, stored or not.
    fn said_total(&self) -> Option<&Total> {
        let is_left_out = !self.list.restricted_kinds.is_empty();
        let total = self.total.as_ref();
        total.filter(|_| self.rows != Some(0) || !is_left_out)
    }

    /// The next page has rows, or the reader asks it for new events.
    fn next_words(&self) -> &'static str {
        if self.is_at_end {
            "Check for new events"
        } else {
            "Next page"
        }
    }

    /// What gets a reader of an empty page to the next event in fewer pages, as the refusal of a filter says it.
    fn faster(&self) -> Option<String> {
        self.list.fix.as_ref().map(|fix| fix.join(", "))
    }

    /// The time from which on a search read the events, while its index is built.
    fn searched_from(&self) -> Option<Html> {
        self.list.searched_from.map(fmt::created_at)
    }

    /// How far a page read that ended at its budget: every event of the filter above it is on this page or before it.
    fn read_to(&self) -> Option<Html> {
        let is_short = self.rows.is_some_and(|rows| rows < self.limit);
        let read_to = self.list.read_to.filter(|_| is_short)?;
        Some(fmt::created_at(read_to))
    }

    fn at(&self) -> Html {
        fmt::instant(self.list.page.as_of_ms, To::Minute)
    }

    /// `Not stored here: a, b and 3 more`, each list of names with its words. To a reader without a token the document says
    /// of a private message what it says of an id that nothing has, whatever the kinds of the filter are, and so does the
    /// page.
    fn names(&self) -> [(&'static str, Vec<String>, usize); 2] {
        let not_found = match self.page.context.reader {
            Reader::Token { .. } => "Not stored here",
            Reader::Visitor | Reader::Stranger => "Not stored here, or shown only with a token",
        };
        [
            (not_found, &self.not_found),
            ("Shown only with a token", &self.restricted),
        ]
        .map(|(words, names)| {
            let shown = names.iter().take(SHOWN).map(|text| short(text)).collect();
            (words, shown, names.len().saturating_sub(SHOWN))
        })
    }

    /// The kinds that the list and the count leave out for a reader without a token; empty with one.
    fn left_out(&self) -> Html {
        self.page.context.kind_links(&self.list.restricted_kinds)
    }
}

/// The address of the document that has the rows of the page.
fn json_of(own: &Address, filter: &Filter) -> String {
    let limit = filter.limit.to_string();
    let with = [("limit", limit.as_str())];
    own.to(JSON, &[], if own.has("limit") { &[] } else { &with })
}

/// The frame of the list and of its refusal.
fn page(
    base: Page,
    address: &Address,
    filter: &Filter,
    as_of_ms: i64,
    json: Option<String>,
) -> Page {
    Page {
        as_of_ms: Some(as_of_ms),
        json: json.into_iter().collect(),
        cli: Some(cli(address, filter)),
        share: Some(Share {
            path: address.to(PATH, &["cursor", "limit"], &[]),
            description: "The stored events of one filter.".to_owned(),
        }),
        ..base
    }
}

/// `sort`: the order of the rows, on a page that has them.
fn title(sort: Option<EventSort>) -> Html {
    let order = sort.map(|sort| match sort {
        EventSort::CreatedAt => "The events that this installation has stored, the newest first",
        EventSort::ArrivedMs => "The events in the order in which this installation stored them",
    });
    Title {
        facts: order.into_iter().map(Html::text).collect(),
        ..Title::at(Place::Events)
    }
    .into()
}

/// The kinds of which a stored event can have lost a tag of the filter.
fn untagged(list: &EventsDoc) -> Option<Html> {
    let why = without_tags(&list.untagged_kinds)?;
    let (what, line) = match list.items {
        None => (
            "Not measured here",
            "There is no count and no list of the events with this tag: “0 events” would say something else.",
        ),
        Some(_) => (
            "There can be more events with this tag",
            "The list has those that are stored with their tags.",
        ),
    };
    let notice = Notice {
        lead: format!("{what}: {why}"),
        lines: vec![Html::text(line)],
        ..Notice::default()
    };
    Some(notice.into())
}

/// The kinds of the filter that this installation does not store.
fn skipped(list: &EventsDoc) -> Option<Html> {
    let kinds: Vec<String> = list.skipped_kinds.iter().map(u16::to_string).collect();
    let (what, which) = match kinds.as_slice() {
        [] => return None,
        [kind] => (format!("Kind {kind} is"), "this kind"),
        kinds => (format!("Kinds {} are", kinds.join(", ")), "these kinds"),
    };
    let line = match list.items {
        None => format!(
            "There is no count and no list of {which}: “0 events” would say something else."
        ),
        Some(_) => format!(
            "The list has no event of {which}. It has those of the other kinds of the filter."
        ),
    };
    let notice = Notice {
        lead: format!("{what} not collected by this installation"),
        lines: vec![Html::text(&line)],
        ..Notice::default()
    };
    Some(notice.into())
}

/// The kinds of the filter that need a token, where there is no list with a line for them.
fn restricted(list: &EventsDoc) -> Option<Html> {
    let kinds: Vec<String> = list.restricted_kinds.iter().map(u16::to_string).collect();
    let kinds = match (&list.items, kinds.as_slice()) {
        (Some(_), _) | (None, []) => return None,
        (None, [kind]) => format!("kind {kind}"),
        (None, kinds) => format!("kinds {}", kinds.join(", ")),
    };
    let line = "They are private messages, gift wraps and the data of applications. This page does not say whether there \
                are any.";
    let notice = Notice {
        lead: format!("Events of {kinds} are shown only with a token"),
        lines: vec![Html::text(line)],
        ..Notice::default()
    };
    Some(notice.into())
}

/// The command that prints the same. A character that a reader cannot see is an escape of the JSON of the filter.
fn cli(address: &Address, filter: &Filter) -> String {
    let filter_text = fmt::visible_json(&filter.canonical());
    let mut command = format!("bigbrotr query {}", shell_word(&filter_text));
    if filter.limit != DEFAULT_LIMIT {
        command.push_str(&format!(" --limit {}", filter.limit));
    }
    if let Some(cursor) = address.values("cursor").next() {
        command.push_str(&format!(" --cursor {}", shell_word(cursor)));
    }
    command
}

/// The view that has the events of the filter: that of one author reads one key range.
fn view(filter: &Filter) -> &'static str {
    match filter.authors.len() {
        _ if filter.sort == EventSort::ArrivedMs => "the by_arrival locator",
        1 => "bb.events_of",
        _ => "bb.event",
    }
}

/// The statement with the events of the filter. `None`: a field has no short condition on the view.
fn sql(filter: &Filter) -> Option<String> {
    let has_no_view = filter.sort == EventSort::ArrivedMs
        || filter.relay.is_some()
        || filter.search.is_some()
        || !filter.coordinates.is_empty();
    let lists = [filter.ids.len(), filter.authors.len(), filter.kinds.len()];
    let tags = filter.tags.values().map(Vec::len);
    if has_no_view || lists.into_iter().chain(tags).any(|n| n > IN_SQL) {
        return None;
    }
    let list = |values: Vec<String>| values.join(", ");
    let kinds = list(filter.kinds.iter().map(u16::to_string).collect());
    let mut conditions = Vec::new();
    let from = match filter.authors.as_slice() {
        [key] => format!("bb.events_of(author = '{}', kinds = [{kinds}])", hex(key.0)),
        authors => {
            if !authors.is_empty() {
                let keys = authors.iter().map(|key| format!("'{}'", hex(key.0)));
                conditions.push(format!("pubkey IN ({})", list(keys.collect())));
            }
            if !kinds.is_empty() {
                conditions.push(format!("kind IN ({kinds})"));
            }
            "bb.event".to_owned()
        }
    };
    if !filter.ids.is_empty() {
        let ids = filter.ids.iter().map(|id| format!("'{}'", hex(id.0)));
        conditions.push(format!("id IN ({})", list(ids.collect())));
    }
    for (letter, values) in &filter.tags {
        let values = list(values.iter().map(|value| fmt::sql_text(value)).collect());
        conditions.push(format!(
            "arrayExists(t -> t[1] = '{letter}' AND t[2] IN ({values}), tags)"
        ));
    }
    conditions.extend(filter.since.map(|s| format!("created_at >= {s}")));
    conditions.extend(filter.until.map(|s| format!("created_at <= {s}")));
    let conditions = match conditions.is_empty() {
        true => String::new(),
        false => format!("\nWHERE {}", conditions.join("\n  AND ")),
    };
    Some(format!(
        "SELECT id, kind, created_at, level, content\nFROM {from}{conditions}\nORDER BY created_at DESC, id ASC\nLIMIT {}",
        filter.limit
    ))
}

/// The page of a filter that gives no list: the form stands open, with what the reader wrote.
#[derive(Template)]
#[template(path = "events-refused.html")]
struct Refused {
    page: Page,
    title: Html,
    form: Form,
    notice: Html,
    status: u16,
    kind: String,
    estimate: Option<(String, String)>,
    /// The forms that the box takes, where no search is what the words could open.
    has_forms: bool,
}

/// The refusal of a filter with a value that is none, each with a sentence that quotes it.
fn wrong(base: Page, address: &Address, errors: &[ProblemField]) -> Html {
    let notice = Notice {
        tone: Tone::Error,
        lead: "This filter cannot be read".to_owned(),
        lines: {
            let lines = errors.iter().map(|e| sentence(address, e));
            lines.chain(without(PATH, address, errors)).collect()
        },
        ..Notice::default()
    };
    Html::of(&Refused {
        page: base,
        title: title(None),
        form: Form {
            is_open: true,
            ..Form::written(address, None)
        },
        notice: notice.into(),
        status: StatusCode::BAD_REQUEST.as_u16(),
        kind: ProblemType::InvalidFilter.name().to_owned(),
        estimate: None,
        has_forms: false,
    })
}

/// `“note” is not a kind: a number from 0 to 65535`. The core shows a value that is short and can be no secret, else its
/// place in the list; the one who wrote it reads it on his page in both cases.
fn sentence(address: &Address, error: &ProblemField) -> Html {
    #[derive(Template)]
    #[template(
        source = r##"{% if let Some(href) = href %}<a href="{{ href }}">{{ label }}</a>: {% endif %}{% if let Some(value) = value %}<code>{{ value }}</code> {% endif %}{{ reason }}."##,
        ext = "html"
    )]
    struct Sentence {
        href: Option<String>,
        label: String,
        value: Option<String>,
        reason: String,
    }
    let field = error.field.as_str();
    let is_there = is_field(field) && !matches!(field, "sort" | "cursor");
    let known = FIELDS.iter().find(|(name, ..)| *name == field);
    let is_list = matches!(field, "ids" | "authors" | "kinds");
    let values = address
        .values(field)
        .flat_map(|value| match is_list {
            true => value.split(',').collect(),
            false => vec![value],
        })
        .collect::<Vec<&str>>();
    let of_shown = values.iter().find_map(|value| {
        let of = |shown: &str| error.reason.strip_prefix(shown);
        let rest = quoted(value).and_then(|shown| of(&shown)).or(of(value))?;
        let reason = rest.trim_start_matches([':', ' ']);
        (reason.len() < rest.len()).then(|| (Some(*value), reason.to_owned()))
    });
    let of_place = || {
        let (at, what) = error
            .reason
            .strip_prefix("value ")?
            .split_once(" is not ")?;
        let value = at.parse().ok().and_then(|at: usize| values.get(at));
        Some((value.copied(), format!("is not {what}")))
    };
    let of_field = || match error.reason.strip_prefix("it ") {
        Some(rest) if rest.starts_with("is not ") && !values.is_empty() => {
            (Some(values[0]), rest.to_owned())
        }
        _ => (None, error.reason.clone()),
    };
    let (value, reason) = of_shown.or_else(of_place).unwrap_or_else(of_field);
    let unknown = !field.is_empty() && !is_field(field);
    Html::of(&Sentence {
        href: is_there.then(|| format!("#f-{}", escape(field))),
        label: known
            .map_or(label(field), |(_, label, ..)| label)
            .to_owned(),
        value: if unknown {
            Some(fmt::visible(field))
        } else {
            value.map(|value| match value {
                "" => "(empty)".to_owned(),
                value => short(value),
            })
        },
        reason: if unknown {
            "is not a field of this form".to_owned()
        } else {
            reason.trim_end_matches('.').to_owned()
        },
    })
}

/// The answer to a filter that gives no list, with the status of `/v1/events`.
fn refusal(base: Page, own: &Address, filter: &Filter, form: Form, e: &ReadError) -> Response {
    let doc = e.problem();
    let status = StatusCode::from_u16(doc.status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
    let seconds = doc.retry_after_s;
    let mut response = super::answer(status, refused(base, own, filter, form, doc, e));
    if let Some(seconds) = seconds {
        let headers = response.headers_mut();
        headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

/// The refusal of a filter over the budget, or of a search that does not run, with each change that helps as a link.
fn refused(
    base: Page,
    own: &Address,
    filter: &Filter,
    form: Form,
    doc: ProblemDoc,
    e: &ReadError,
) -> Html {
    let is_broad = matches!(e, ReadError::QueryTooBroad { .. });
    let json = base.context.json(json_of(own, filter));
    let fits = doc.fits.flatten().map(|fits| fits.since);
    let is_ops = base.context.reader.is_ops();
    // `while_built` says a command for the host in the words of the page
    let is_waiting = matches!(e, ReadError::SearchBuilding { .. });
    let adds = (doc.fix.iter()).filter(|way| is_ops || is_waiting || !is_for_host(way));
    let status = base.context.to("/status", "").filter(|_| is_ops);
    let from = match e {
        ReadError::SearchBuilding { from, .. } => *from,
        _ => None,
    };
    let adds = adds.map(|fix| match e {
        ReadError::SearchBuilding { .. } => while_built(fix, from, status.clone(), own, filter),
        _ => change(fix, fits, own, filter),
    });
    let detail = match from {
        // the document has the seconds
        Some(from) => doc.detail.replace(&from.to_string(), &created_day(from)),
        None => doc.detail,
    };
    let detail = fmt::said(&format!("{}.", detail.trim_end_matches('.')));
    let whole = "BigBrotr never returns part of a list as if it were the whole.";
    let notice = Notice {
        tone: Tone::Error,
        lead: match is_broad {
            true => "This filter needs more reading than one page may do".to_owned(),
            false => doc.title,
        },
        lines: [detail]
            .into_iter()
            .chain(is_broad.then(|| Html::text(whole)))
            .collect(),
        adds: adds.collect(),
        ..Notice::default()
    };
    Html::of(&Refused {
        page: Page {
            as_of_ms: None,
            share: None,
            ..page(base, own, filter, 0, json)
        },
        title: title(None),
        form: Form {
            is_open: true,
            ..form
        },
        notice: notice.into(),
        status: doc.status,
        kind: doc.kind.rsplit('#').next().unwrap_or_default().to_owned(),
        estimate: doc
            .estimate
            .filter(|_| is_ops)
            .map(|e| (thousands(e.rows), e.plan)),
        has_forms: matches!(e, ReadError::SearchUnavailable(NoSearch::Off)),
    })
}

/// One `fix` of a search whose range has no month in the index, for a reader of the page: the program that reads the
/// document gets the seconds and the command.
fn while_built(
    fix: &str,
    from: Option<u64>,
    status: Option<String>,
    address: &Address,
    filter: &Filter,
) -> Add {
    let from = from.filter(|_| fix.starts_with("ask with since="));
    match from {
        Some(from) => Add {
            // an end before that time leaves nothing to search
            href: Some(match filter.until.is_some_and(|until| until < from) {
                true => address.to(
                    PATH,
                    &["cursor", "month", "until"],
                    &[("since", &from.to_string())],
                ),
                false => address.to(PATH, &["cursor", "month"], &[("since", &from.to_string())]),
            }),
            text: "search what the index has".to_owned(),
            why: format!("created from {} on", created_day(from)),
        },
        None => Add {
            href: status,
            text: "search again when the index is built".to_owned(),
            why: String::new(),
        },
    }
}

/// One `fix` of the refusal. A field to add or to shorten leads to its input, and a shorter range to its list: from
/// `fits`, the time from which the filter is estimated inside the budget, else of the last days of its range.
fn change(fix: &str, fits: Option<u64>, address: &Address, filter: &Filter) -> Add {
    let field = ["add ", "fewer "]
        .iter()
        .find_map(|verb| fix.strip_prefix(verb));
    let field = field.map(|field| field.trim_end_matches(" values"));
    if let Some(field) =
        field.filter(|field| FIELDS.iter().any(|(name, ..)| name == field) || address.has(field))
    {
        return Add {
            href: Some(format!("#f-{}", escape(field))),
            text: fix.to_owned(),
            why: String::new(),
        };
    }
    // the kinds of the index stand in the sentence of the refusal
    if fix.ends_with("leave out search") {
        return Add {
            href: Some(address.to(PATH, &["cursor", "search"], &[])),
            text: fix.to_owned(),
            why: String::new(),
        };
    }
    if fix != "narrow since/until" {
        return Add {
            href: None,
            text: fix.to_owned(),
            why: String::new(),
        };
    }
    let now_s = u64::try_from(now_ms() / 1000).unwrap_or_default();
    let until = filter.until.map_or(now_s, |until| until.min(now_s));
    let since = fits.unwrap_or_else(|| {
        let shorter = until.saturating_sub(NARROW_S);
        shorter.max(filter.since.unwrap_or_default())
    });
    let href = address.to(PATH, &["cursor", "month"], &[("since", &since.to_string())]);
    Add {
        href: Some(href),
        text: fix.to_owned(),
        why: format!("created from {} on", created_day(since)),
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::{KindRange, MissingWord};
    use bigbrotr_core::policy::KindRuns;

    use super::super::html::read;
    use super::*;

    fn address(query: &str) -> Address {
        Address::of(&params::pairs(query).unwrap())
    }

    const READY: SearchNow = SearchNow {
        surface: SearchSurface::Ready,
        reads: true,
        progress: None,
    };

    /// The page of the document `events-1.json` of the core with the changes of `change`, for `query`, with the `total`.
    fn page_of(query: &str, change: impl Fn(&mut EventsDoc), total: Option<Total>) -> String {
        let doc = include_str!("../../../core/tests/golden/events-1.json");
        let mut doc: EventsDoc = serde_json::from_str(doc).unwrap();
        change(&mut doc);
        let address = address(query);
        let filter = Asked::of_parameters(address.0.clone(), 0).unwrap().filter;
        let form = Form::new(&address, &filter, READY);
        let asked = Shown {
            own: &address,
            filter: &filter,
            is_first: !address.has("cursor"),
            total,
            behind: Some("stored here so far; 1 of 3 relays read for this time".to_owned()),
            later: None,
            uncollected: None,
        };
        Html::of(&EventsPage::new(Page::default(), &asked, form, &doc)).to_string()
    }

    // Property: a list of which no kind is stored is not drawn, and the page says which kinds and never "0 events"; with
    // one stored kind the list stands under that line. Source of truth: docs/spec/web.md#events.
    #[test]
    fn a_skipped_kind_is_no_empty_list() {
        let none = |doc: &mut EventsDoc| {
            doc.items = None;
            doc.skipped_kinds = vec![20_001];
        };
        let page = page_of("kinds=20001", none, None);
        let lead = "Kind 20001 is not collected by this installation";
        assert!(page.contains(lead), "{page}");
        assert!(!page.contains("id=\"list\""), "{page}");
        let some = |doc: &mut EventsDoc| doc.skipped_kinds = vec![20_001];
        let page = page_of("kinds=1,20001", some, None);
        assert!(
            page.contains(lead) && page.contains("id=\"list\""),
            "{page}"
        );
    }

    // Property: a list of which nothing is found because a kind can have lost the tag of the filter is not drawn, and the
    // page says why and never "0 events"; one with events stands, and the page names the kinds and says "at least".
    // Source of truth: docs/spec/web.md#events.
    #[test]
    fn a_lost_tag_is_no_empty_list() {
        let none = |doc: &mut EventsDoc| {
            doc.items = None;
            doc.untagged_kinds = vec![KindRange::One(7)];
            doc.missing.0 = vec![("items".to_owned(), MissingWord::NotMeasured)];
        };
        let why = "stored events of kind 7 can be without their tags";
        let page = page_of("kinds=1,7", none, None);
        let lead = format!("Not measured here: {why}");
        assert!(page.contains(&lead), "{page}");
        assert!(!page.contains("id=\"list\""), "{page}");
        assert!(!page.contains("only with a token"), "{page}");
        // with no list the page still names the kinds that need a token
        let beside = |doc: &mut EventsDoc| {
            none(doc);
            doc.restricted_kinds = vec![4];
        };
        let page = page_of("kinds=1,4,7", beside, None);
        let token = "Events of kind 4 are shown only with a token";
        assert!(page.contains(&lead) && page.contains(token), "{page}");
        let some = |doc: &mut EventsDoc| doc.untagged_kinds = vec![KindRange::One(7)];
        let page = page_of("kinds=1,7", some, Some(Total::AtLeast(2)));
        let lead = format!("There can be more events with this tag: {why}");
        assert!(
            page.contains(&lead) && page.contains("id=\"list\""),
            "{page}"
        );
        let total = "At least <span class=\"d\">2</span> events match";
        assert!(page.contains(total), "{page}");
    }

    // Property: a reader without a token is told which kinds the list leaves out, and which of the asked coordinates need a
    // token; an id that is not found can be that of a private message, and no word says that it is not stored; a filter of
    // such kinds alone has no list. With a token no word of it is there. Source of truth: docs/spec/security.md#public-mode.
    #[test]
    fn a_visitor_reads_what_is_left_out() {
        let visitor = |doc: &mut EventsDoc| {
            doc.restricted_kinds = vec![4, 78];
            doc.restricted = Some(vec!["ab".repeat(32)]);
        };
        let page = read(&page_of("since=1", visitor, None));
        let line = "The kinds 4, 78 (private messages and the data of applications) are left out, stored or not";
        assert!(
            page.contains(line) && page.contains("Shown only with a token: "),
            "{page}"
        );
        let none = |doc: &mut EventsDoc| {
            doc.restricted_kinds = vec![4];
            doc.items = None;
        };
        let page = page_of("kinds=4", none, None);
        let lead = "Events of kind 4 are shown only with a token";
        assert!(page.contains(lead), "{page}");
        assert!(
            !page.contains("id=\"list\"") && !page.contains("not collected"),
            "{page}"
        );
        let asked = |kinds: &'static [u16]| {
            move |doc: &mut EventsDoc| {
                doc.restricted_kinds = kinds.to_vec();
                doc.not_found = Some(vec!["cd".repeat(32)]);
                (doc.items, doc.page.next) = (Some(Vec::new()), None);
            }
        };
        let id = "cd".repeat(32);
        let of_id = format!("ids={id}");
        let page = read(&page_of(&of_id, asked(&[4, 78]), Some(Total::Is(0))));
        for words in [
            "Not stored here, or shown only with a token: cdcd",
            "No event that is shown without a token matches this filter.",
        ] {
            assert!(page.contains(words), "{words}: {page}");
        }
        for words in ["No stored event", "0 events"] {
            assert!(!page.contains(words), "{words}: {page}");
        }
        // the id can be of a kind that the filter does not have
        let page = read(&page_of(&format!("ids={id}&kinds=1"), asked(&[]), None));
        let words = "Not stored here, or shown only with a token: cdcd";
        assert!(page.contains(words), "{page}");
        let page = page_of("kinds=1", |_| {}, None);
        assert!(!page.contains("only with a token"), "{page}");
    }

    // Property: a list by arrival is at its end only on the empty page that gives its own cursor back; every other page
    // leads on, also an empty one. Source of truth: docs/spec/api.md#arrival, "The end of the data".
    #[test]
    fn an_arrival_ends_at_its_own_cursor() {
        let cursor = {
            let doc = include_str!("../../../core/tests/golden/events-1.json");
            let doc: EventsDoc = serde_json::from_str(doc).unwrap();
            doc.page.next.unwrap()
        };
        let empty = |doc: &mut EventsDoc| doc.items = Some(Vec::new());
        let at = |query: &str| page_of(query, empty, None);
        let end = at(&format!("sort=arrived_ms&cursor={cursor}"));
        assert!(end.contains(">Check for new events</a>"), "{end}");
        assert!(end.contains("the end of the data at"), "{end}");
        for query in ["sort=arrived_ms", "kinds=1"] {
            let page = at(query);
            assert!(page.contains(">Next page</a>"), "{query}: {page}");
            assert!(!page.contains("No stored event"), "{query}: {page}");
        }
    }

    // Property: a page that ends before its limit says how far it read, and a full one does not. Source of truth:
    // `read_to` of docs/spec/api.md#res-events.
    #[test]
    fn a_short_page_says_how_far_it_read() {
        let read = |doc: &mut EventsDoc| doc.read_to = Some(1_795_874_591);
        let words =
            "after <span class=\"d\"><span class=\"nowrap\">2026-11-28</span> 14:03:11</span>";
        let page = page_of("kinds=1", read, None);
        assert!(page.contains(words), "{page}");
        let page = page_of("kinds=1&limit=2", read, None);
        assert!(!page.contains("This page ends here"), "{page}");
        let page = page_of("kinds=1", |doc| doc.read_to = None, None);
        assert!(!page.contains("This page ends here"), "{page}");
    }

    // Property: the number beside the rows says whether it is all of them, a bound, or what collect has written. Source of
    // truth: docs/spec/web.md#total.
    #[test]
    fn a_total_says_what_it_is() {
        for (total, words) in [
            (Total::Is(1), "<span class=\"d\">1</span> event matches"),
            (
                Total::AtLeast(1),
                "At least <span class=\"d\">1</span> event matches",
            ),
            (
                Total::Is(1_200),
                "<span class=\"d\">1,200</span> events match",
            ),
            (
                Total::MoreThan(10_000),
                "More than <span class=\"d\">10,000</span> events match",
            ),
            (
                Total::AtMost(12),
                "At most <span class=\"d\">12</span> events match",
            ),
            (
                Total::Stored(5),
                "<span class=\"d\">5</span> events stored so far",
            ),
        ] {
            let page = page_of("kinds=1", |_| {}, Some(total));
            assert!(page.contains(words), "{words}: {page}");
        }
    }

    // Property (`web::refused_filter_keeps_the_form`): the page of a filter that nobody can read quotes each wrong value
    // with what it must be, leads to its field and to the filter without it, and the field has what the reader wrote.
    // Source of truth:
    // docs/spec/web.md#events, and the limits of docs/spec/api.md#query-core.
    #[test]
    fn a_wrong_value_is_quoted() {
        let page = |query: &str| {
            let address = address(query);
            let errors = match Asked::of_parameters(address.0.clone(), 0) {
                Err(ReadError::InvalidFilter { errors }) => errors,
                other => panic!("{query}: {other:?}"),
            };
            wrong(Page::default(), &address, &errors).to_string()
        };
        for (query, field, words) in [
            (
                "kinds=1,note",
                "f-kinds",
                "<code>note</code> is not a kind: a number from 0 to 65535.",
            ),
            (
                "kinds=65536",
                "f-kinds",
                "<code>65536</code> is not a kind: a number from 0 to 65535.",
            ),
            (
                "limit=501",
                "f-limit",
                "<code>501</code> is not a number from 0 to 500.",
            ),
            (
                "ids=abc",
                "f-ids",
                "<code>abc</code> is not an event id (64 hex, note1 or nevent1).",
            ),
            (
                "since=soon",
                "f-since",
                "<code>soon</code> is not Unix seconds",
            ),
            (
                "relay=nos%20lol",
                "f-relay",
                "<code>nos lol</code> is not a relay, as nos.lol or wss://nos.lol",
            ),
            (
                "kind=1",
                "",
                "<code>kind</code> is not a field of this form.",
            ),
        ] {
            let page = page(query);
            assert!(page.contains(words), "{query}: {page}");
            assert!(page.contains("<details class=\"filters\" open>"), "{query}");
            if !field.is_empty() {
                assert!(
                    page.contains(&format!("<a href=\"#{field}\">")),
                    "{query}: {page}"
                );
                let value = query.split_once('=').unwrap().1.replace("%20", " ");
                let kept = format!("value=\"{}\"", value.replace(',', ", "));
                assert!(page.contains(&kept), "{query}: {kept}: {page}");
            }
        }
        let out = "<a href=\"/events?kinds=1\">The same page without <code>since</code></a>.";
        let both = page("kinds=1&since=soon");
        assert!(both.contains(out), "{both}");
        let hostile = page("kinds=%22%3E%3Cscript%3E&%3Cb%3E=1");
        assert!(
            !hostile.contains("<script>") && !hostile.contains("<b>="),
            "{hostile}"
        );
    }

    // Property: the list of the events that are dated later names no moving end, so its link shows them also tomorrow.
    // Source of truth: `Newest::end`, which gives a filter with an end none.
    #[test]
    fn the_later_events_have_a_link_that_stays() {
        let own = address("kinds=1&limit=50");
        let later = Later::of(1_000, Some(Ok(Some(3))), false, &own).unwrap();
        assert_eq!(
            later.href,
            format!("/events?kinds=1&limit=50&since=1001&until={}", u64::MAX)
        );
        assert_eq!(later.words(), "3 events are");
        let query = later.href.split_once('?').unwrap().1;
        let shown = Filter::of_parameters(&params::pairs(query).unwrap(), 0).unwrap();
        assert_eq!(Newest::AtNow(1_798_104_233_000).end(&shown), None);
        let none = Later::of(1_000, Some(Ok(Some(0))), true, &own);
        assert!(none.is_none());
        let least = Later::of(1_000, Some(Ok(Some(3))), true, &own);
        assert_eq!(least.unwrap().words(), "At least 3 events are");
    }

    // Property: each change that the refusal names is a link that makes it: to the input of its field, which the page
    // has, or to the same filter with a shorter range; the page says what the document of the refusal says: the time of
    // a request, or the rows of the budget when these did not suffice. Source of truth: the `fix` of the core.
    #[test]
    fn a_refusal_leads_to_each_change() {
        let address = address("kinds=1&%23x=a&%23x=b&since=5&limit=500");
        let filter = Asked::of_parameters(address.0.clone(), 0).unwrap().filter;
        let fix = [
            "add authors",
            "fewer #x values",
            "narrow since/until",
            "use SQL for scans",
        ];
        let refusal = |cause: bigbrotr_query::TooBroad, fits: Option<u64>| {
            let e = ReadError::QueryTooBroad {
                budget: Some(bigbrotr_query::Budget::ANONYMOUS),
                cause,
                fix: fix.map(str::to_owned).to_vec(),
                fits,
            };
            let form = Form::new(&address, &filter, READY);
            refused(Page::default(), &address, &filter, form, e.problem(), &e).to_string()
        };
        // 2026-11-28 14:03:11 UTC, the time from which the core found that the filter fits
        let time = bigbrotr_query::TooBroad::Time(None);
        let page = refusal(time, Some(1_795_874_591));
        assert!(
            page.contains("since=1795874591\">narrow since/until</a>"),
            "{page}"
        );
        assert!(page.contains("created from 2026-11-28 on"), "{page}");
        let page = refusal(time, None);
        assert!(
            page.contains(r##"<a href="#f-authors">add authors</a>"##),
            "{page}"
        );
        assert!(page.contains(r#"id="f-authors""#), "{page}");
        assert!(
            page.contains(r##"<a href="#f-%23x">fewer #x values</a>"##),
            "{page}"
        );
        assert!(
            page.contains(r##"id="f-#x""##) && page.contains(r##"id="f-#x-1""##),
            "{page}"
        );
        let narrow = page.split(">narrow since/until</a>").next().unwrap();
        let narrow = narrow.rsplit_once("href=\"").unwrap().1;
        assert!(
            narrow.starts_with("/events?kinds=1&#38;%23x=a&#38;%23x=b&#38;limit=500&#38;since=1"),
            "{narrow}"
        );
        assert!(page.contains("<li>use SQL for scans</li>"), "{page}");
        let said = r#"the time of the request ended; a request has <span class="d">5</span> s."#;
        assert!(page.contains(said), "{page}");
        assert!(page.contains("<details class=\"filters\" open>"), "{page}");
        let page = refusal(bigbrotr_query::TooBroad::RowLimit(None), None);
        assert!(page.contains("the budget is"), "{page}");
    }

    // Property: a refusal of a search speaks to a reader of the page: a change that the page can make is a link, a time is a
    // day, the search with the change has a range that is not empty, and only an operator is led to the status page. Source
    // of truth: docs/spec/web.md#search and #access.
    #[test]
    fn a_search_that_waits_leads_on() {
        // 2026-11-28 14:03:11 UTC
        let from = 1_795_874_591;
        let page_of = |reader, query: &str, e: ReadError| {
            let context = Context {
                reader,
                mounted: super::super::pages().mounted(),
                ..Context::default()
            };
            let address = address(query);
            let filter = Asked::of_parameters(address.0.clone(), 0).unwrap().filter;
            let form = Form::new(&address, &filter, READY);
            let base = Page {
                context,
                ..Page::default()
            };
            refused(base, &address, &filter, form, e.problem(), &e).to_string()
        };
        let page = |query: &str, e| page_of(Reader::Visitor, query, e);
        let building = |from| ReadError::SearchBuilding { progress: 41, from };
        for query in ["search=zebra&until=5", "search=zebra"] {
            let page = page(query, building(Some(from)));
            assert!(
                page.contains("href=\"/events?search=zebra&#38;since=1795874591\">search what the index has</a>"),
                "{page}"
            );
            let words = page.replace("since=1795874591", "");
            assert!(!words.contains("1795874591"), "{words}");
            assert!(page.contains("created from 2026-11-28 on"), "{page}");
        }
        let again = "search again when the index is built";
        let none = page("search=zebra", building(None));
        assert!(!none.contains("bigbrotr status"), "{none}");
        assert!(none.contains(again) && !none.contains("/status"), "{none}");
        let operator = Reader::Token {
            ops: true,
            public: true,
        };
        let none = page_of(operator, "search=zebra", building(None));
        let link = format!("<a href=\"/status\">{again}</a>");
        assert!(none.contains(&link), "{none}");
        let kinds = NoSearch::Kinds(KindRuns::readable());
        let kinds = page("search=zebra&kinds=7", ReadError::SearchUnavailable(kinds));
        assert!(
            kinds.contains("href=\"/events?kinds=7\">ask for a kind that the index holds, or leave out search</a>"),
            "{kinds}"
        );
    }

    // Property: a text of a filter stays one literal of the statement, and a filter with no view has no statement.
    // Source of truth: the escapes of a string literal of ClickHouse, a backslash and a quote.
    #[test]
    fn a_value_is_one_literal() {
        let of = |query: &str| {
            let filter = Filter::of_parameters(&params::pairs(query).unwrap(), 0).unwrap();
            sql(&filter)
        };
        let statement = of("%23t=a%27%29%5C&kinds=1&since=5").unwrap();
        assert_eq!(
            statement,
            "SELECT id, kind, created_at, level, content\nFROM bb.event\nWHERE kind IN (1)\n  AND arrayExists(t -> t[1] \
             = 't' AND t[2] IN ('a\\')\\\\'), tags)\n  AND created_at >= 5\nORDER BY created_at DESC, id ASC\nLIMIT 100"
        );
        let query = "%23t=a%E2%80%AEb";
        let filter = Filter::of_parameters(&params::pairs(query).unwrap(), 0).unwrap();
        let command = cli(&address(query), &filter);
        assert!(command.contains(r#""a\u202eb""#), "{command}");
        let hidden = of(query).unwrap();
        assert!(hidden.contains("('a\\xE2\\x80\\xAEb')"), "{hidden}");
        for query in ["relay=wss://r1.example", "sort=arrived_ms"] {
            assert_eq!(of(query), None, "{query}");
        }
    }
}
