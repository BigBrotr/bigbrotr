//! The list of relays (docs/spec/web.md#relay-list), in two views of one document: `directory`, what each relay offers to
//! a person who chooses one, and `collection`, what this installation has from each. The parameters are those of
//! `/v1/relays`.

use askama::Template;
use axum::extract::RawQuery;
use bigbrotr_core::doc::{
    CollectionOf, CollectionRole, CollectionScope, DmWithoutAuth, Health, MissingWord,
    RelayCountsDoc, RelayItem, RelayScope, RelayState, RelaysBy, RelaysDoc,
};
use bigbrotr_core::{relay_state, shell_word};
use bigbrotr_query::{ReadError, RelayFilter, Sort, missing};
use serde::Deserialize;

use super::address::Address;
use super::blocks::{Answer, Choice, Choices, Notice, Source, Title, failed};
use super::filters::Filters;
use super::fmt;
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Page, Place, Reader};
use super::relay;
use super::relay_cells as cells;
use super::state;
use crate::http::Problem;
use crate::http::api::now_ms;
use crate::http::api::relays::matching;
use crate::http::params::{self, Params};

pub(super) const PATH: &str = Place::Relays.path();
const JSON: &str = "/v1/relays";
/// The sizes of a page; the first is that of a request that names none.
const SIZES: [u16; 3] = [50, 100, 500];
/// The parameters of the page alone.
const OWN: [&str; 1] = ["view"];

/// A ready filter: its words, and the parameter that it is.
const PRESETS: [(&str, &str, &str); 4] = [
    ("Tor", "network", "tor"),
    ("NIP-77 tested", "nip", "77"),
    ("Search (NIP-50)", "nip", "50"),
    ("Paid", "requires", "payment"),
];
const NETWORKS: [&str; 4] = ["clearnet", "tor", "i2p", "loki"];
const HEALTH: [&str; 3] = ["up", "down", "unknown"];
const STATES: [&str; 4] = ["active", "dormant", "alias", "blocked"];
const NIPS: [(&str, &str); 4] = [
    ("77", "77 tested"),
    ("42", "42 tested"),
    ("50", "50 declared"),
    ("45", "45 declared"),
];
const SOFTWARE: [&str; 3] = ["strfry", "khatru", "nostr-rs-relay"];

/// What the list answers (docs/spec/web.md#relay-list).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum View {
    Directory,
    Collection,
}

impl View {
    fn word(self) -> &'static str {
        match self {
            View::Directory => "directory",
            View::Collection => "collection",
        }
    }
}

pub(super) async fn relays(
    visit: Visit,
    RawQuery(query): RawQuery,
    mut p: Params,
) -> Result<Html, Problem> {
    let view: Option<View> = p.one("view", params::word);
    let mut filter = matching(&mut p);
    // the form of a part of a host sends its field also when it is empty, and a keyboard adds a space: the address, which
    // the documents of the page are written from, has neither
    let q = filter.q.map(|q| q.trim().to_owned());
    filter.q = q.filter(|q| !q.is_empty());
    let sort: Option<Sort> = p.one("sort", params::word);
    let asked = p.page();
    p.done()?;
    let address = Address::of(&params::pairs(query.as_deref().unwrap_or_default())?);
    let (q, budget) = (visit.query(), visit.budget());
    let here = q.collection().await?;
    let view = view.unwrap_or(match visit.context().reader {
        Reader::Token { .. } => View::Collection,
        Reader::Visitor | Reader::Stranger => View::Directory,
    });
    let limit = if address.has("limit") {
        asked.limit
    } else {
        SIZES[0]
    };
    let read = async |filter: &RelayFilter| q.relays(filter, limit, asked.after(), budget).await;
    // the count of the whole scope, which the home has too
    let scope = RelayFilter {
        scope: filter.scope,
        ..RelayFilter::default()
    };
    let list = async {
        let by_reach = view == View::Directory && sort.is_none() && asked.after().is_none();
        filter.sort = sort.or(by_reach.then_some(Sort::ReachableShare));
        let mut doc = read(&filter).await?;
        // the relays with a reach come first: with none here, no relay has one
        if by_reach && doc.items.first().is_some_and(|item| item.reach.is_none()) {
            filter.sort = None;
            doc = read(&filter).await?;
        }
        Ok::<_, ReadError>((doc, q.started(&filter)))
    };
    let health = async {
        match here.roles.contains(&CollectionRole::Census) {
            true => Some(q.relay_counts(&scope, RelaysBy::Health, budget).await),
            false => None,
        }
    };
    let (list, health) = visit.both(list, health).await;
    let (doc, filter) = list?;
    let asked = Asked {
        view,
        limit,
        address,
        filter,
        here,
    };
    Ok(Html::of(&ListPage::new(
        visit.at(Place::Relays),
        &asked,
        &doc,
        health,
        now_ms(),
    )))
}

/// The request of a page, with what it leaves to the page.
struct Asked {
    view: View,
    limit: u16,
    address: Address,
    filter: RelayFilter,
    /// What this installation collects from.
    here: CollectionScope,
}

impl Asked {
    fn is_known(&self) -> bool {
        self.filter.scope == Some(RelayScope::Known)
    }

    fn scope(&self) -> &'static str {
        if self.is_known() {
            "known"
        } else {
            "collected"
        }
    }

    /// The name of a view, which is that of its table.
    fn name(&self, view: View) -> &'static str {
        match view {
            View::Directory => "What each relay offers",
            View::Collection if self.runs(CollectionRole::Collect) => {
                "What this installation has from each relay"
            }
            View::Collection if self.runs(CollectionRole::Census) => {
                "The relays that the census checks"
            }
            View::Collection => "The relays that the record names",
        }
    }

    fn sort(&self) -> &'static str {
        match self.filter.sort.unwrap_or_default() {
            Sort::Events30d => "events_30d",
            Sort::Events => "events",
            Sort::Relay => "relay",
            Sort::OpenP50Ms => "open_p50_ms",
            Sort::LastCheckMs => "last_check_ms",
            Sort::ReachableShare => "reachable_share",
            Sort::UnexplainedShare => "unexplained_share",
        }
    }

    fn runs(&self, role: CollectionRole) -> bool {
        self.here.roles.contains(&role)
    }

    /// The document of this page.
    fn json(&self) -> String {
        let limit = self.limit.to_string();
        let own = [
            ("scope", self.scope()),
            ("sort", self.sort()),
            ("limit", &limit),
        ];
        self.address.to(JSON, &OWN, &own)
    }

    /// The command that prints the same list.
    fn cli(&self) -> String {
        let mut words = vec![
            "bigbrotr relay list".to_owned(),
            format!("--scope {}", self.scope()),
        ];
        for name in [
            "state", "health", "socket", "network", "nip", "software", "requires", "writes",
            "country", "q",
        ] {
            let given: Vec<&str> = self.address.values(name).collect();
            if !given.is_empty() {
                words.push(format!("--{name} {}", shell_word(&given.join(","))));
            }
        }
        words.push(format!("--sort {}", self.sort()));
        // a part of a host is a text of the request
        fmt::visible(&words.join(" "))
    }
}

/// A column of the table: its head, and its cell in each row.
struct Column {
    /// The label of a cell where the table is a list, on a phone.
    label: &'static str,
    /// The head in two lines: a table of numbers is as wide as its longest word.
    head: [String; 2],
    title: Option<&'static str>,
    /// The classes of a cell.
    class: &'static str,
    sort: Option<Sorting>,
    cells: Vec<Html>,
    /// What the column counts.
    method: &'static str,
}

/// The link that sorts by a column.
struct Sorting {
    href: String,
    /// The list is sorted by it.
    is_here: bool,
    /// The least value comes first.
    is_up: bool,
}

impl Column {
    fn is_number(&self) -> bool {
        self.class == "num"
    }
}

/// A row of the table: its relay, and the value of its box in the form that compares.
struct Row {
    relay: Html,
    /// The whole URL; `None` where a document hides the path, which no form can send.
    url: Option<String>,
    /// The name of the box.
    host: String,
}

/// The columns of the view in their order, each with a value or the word for none in every row. A column that says
/// nothing at all is not one: `is_said`.
struct Columns<'a> {
    items: &'a [RelayItem],
    asked: &'a Asked,
    all: Vec<Column>,
    /// The columns that no relay of the page has a value in, by the word of the document for them.
    unsaid: Vec<(&'static str, Vec<&'static str>)>,
}

impl Columns<'_> {
    fn sort(&self, by: Option<&str>) -> Option<Sorting> {
        let by = by?;
        Some(Sorting {
            href: self.asked.address.to(PATH, &["cursor"], &[("sort", by)]),
            is_here: self.asked.sort() == by,
            is_up: by == "open_p50_ms",
        })
    }

    /// The column of the field `path`: `cell` of each item, else the word that its document gives for it.
    fn push(
        &mut self,
        path: &str,
        column: (&'static str, [String; 2], &'static str, &'static str),
        sort: Option<&str>,
        cell: impl Fn(&RelayItem) -> Option<Html>,
    ) {
        let (label, head, class, method) = column;
        let cells: Vec<Option<Html>> = self.items.iter().map(cell).collect();
        if cells.iter().all(Option::is_none) {
            let word = self.items.first();
            let word = word.and_then(|item| state::word(path, &item.missing));
            if let Some(word) = word.filter(|_| self.asked.view == View::Collection) {
                match self.unsaid.iter_mut().find(|(of, _)| *of == word.label()) {
                    Some((_, columns)) => columns.push(label),
                    None => self.unsaid.push((word.label(), vec![label])),
                }
            }
            return;
        }
        let shown = cells.into_iter().zip(self.items);
        let shown = shown.map(|(cell, item)| state::value(cell, path, &item.missing));
        self.all.push(Column {
            label,
            head,
            title: match path {
                "health" => Some(cells::HEALTH),
                "software" => Some(method),
                _ => None,
            },
            class,
            sort: self.sort(sort),
            cells: shown.collect(),
            method,
        });
    }
}

fn one_line(head: &str) -> [String; 2] {
    [head.to_owned(), String::new()]
}

fn two_lines(first: &str, second: &str) -> [String; 2] {
    [first.to_owned(), second.to_owned()]
}

fn columns<'a>(items: &'a [RelayItem], asked: &'a Asked, now_ms: i64) -> Columns<'a> {
    let mut c = Columns {
        items,
        asked,
        all: Vec::new(),
        unsaid: Vec::new(),
    };
    let checks = asked.runs(CollectionRole::Census);
    let collects = asked.runs(CollectionRole::Collect);
    let is_directory = asked.view == View::Directory;
    if asked.is_known() || !asked.filter.state.is_empty() {
        let about = "State: active, or dormant after 7 days without an answer or 30 days of refusals; an alias is \
                     another address of a relay; the operator of this installation blocks a relay.";
        let column = ("state", one_line("State"), "nowrap", about);
        c.push("state", column, None, |item| Some(state_of(item)));
    }
    if checks {
        let column = ("health", one_line("Health"), "w r hc", cells::HEALTH);
        c.push("health", column, None, |item| health(item, now_ms));
    }
    if is_directory {
        let about = "Reachable, 30 d: the reachable time over the time with a result, from the census, in the last 30 \
                     closed days; under it the hours that it rests on. The hours with no result are unknown, and are in \
                     neither part.";
        let head = two_lines("Reachable,", "30 d");
        c.push(
            "reach",
            ("reachable, 30 d", head, "num", about),
            Some("reachable_share"),
            |item| item.reach.as_ref().map(cells::reach),
        );
    }
    if is_directory || !collects {
        let about = "Open, median 24 h: the median of the open checks of 24 h, from the TCP connect to the open \
                     WebSocket. A time compares only inside one network: \"edge\" is the time to the edge of a CDN, not \
                     to the relay, and a Tor relay is reached through a circuit.";
        let head = two_lines("Open,", "median 24 h");
        // a list sorted by a time of two networks would compare them
        let by = (asked.filter.network.len() == 1).then_some("open_p50_ms");
        c.push(
            "open_p50_ms",
            ("open, median 24 h", head, "num", about),
            by,
            |item| {
                let ms = cells::latency(item.open_p50_ms?);
                let path = cells::path_of(item.network, item.cdn.as_deref());
                Some(match path {
                    Some(path) => cells::based(ms, Html::text(path), None),
                    None => ms,
                })
            },
        );
    }
    if is_directory {
        choice(&mut c);
    }
    // in the directory it stands in the place of the reach, by which the list is sorted
    if collects && (!is_directory || c.all.iter().all(|column| column.label != "reachable, 30 d")) {
        let about = "Events seen, 30 d: the events of the last 30 days, by their own date, that this installation saw on \
                     the relay.";
        let head = two_lines("Events seen,", "30 d");
        c.push(
            "events_30d",
            ("events seen, 30 d", head, "num", about),
            Some("events_30d"),
            |item| item.events_30d.map(fmt::rounded),
        );
    }
    // nothing new comes: what the record has of each relay is all that it will have
    if !collects {
        let about = "Events seen: the events of the record that were seen on the relay, those that an import says included, \
                     up to the last closed day.";
        let column = ("events seen", one_line("Events seen"), "num", about);
        c.push("events", column, Some("events"), |item| {
            item.events.flatten().map(fmt::rounded)
        });
    }
    if !is_directory && collects {
        record(&mut c);
    }
    if !is_directory && checks {
        let about = "Last check: how long ago the census checked the relay last, and why that check failed. A relay \
                     whose host is paused after a refusal shows its last check before the pause.";
        let column = ("last check", one_line("Last check"), "w lc", about);
        c.push("last_check_ms", column, Some("last_check_ms"), |item| {
            last_check(item, now_ms)
        });
    }
    if is_directory || !collects {
        let about = "Software, NIPs: as the relay declares them. A NIP in the strong weight was seen to work here.";
        c.push(
            "software",
            ("software, NIPs", one_line("Software, NIPs"), "w", about),
            None,
            |item| {
                let nips = cells::nips(item.declared_nips.as_deref(), &item.tested_nips);
                match cells::software(item.software.as_deref(), item.version.as_deref()) {
                    Some(software) => Some(match nips {
                        Some(nips) => cells::based(software, nips, None),
                        None => software,
                    }),
                    None => nips,
                }
            },
        );
    }
    c
}

/// The columns of what a person who chooses a relay asks of it. The words are those of the document
/// (docs/spec/api.md#relay-facts).
fn choice(c: &mut Columns<'_>) {
    let about = "Access: what the relay asks for before it serves, as its NIP-11 document states or as it asked here; the \
                 title of a cell says which of the two. A document that states no demand is no proof that the relay is \
                 open: a check has to read it.";
    let column = ("access", one_line("Access"), "nowrap", about);
    c.push("access", column, None, |item| {
        item.access.as_ref().map(cells::access)
    });
    let about = "Writes: what the relay did with a test event of this installation, from \"refused\" to \"stored, kept \
                 24 h\". Not tested: the write probe is off, or it has not written to the relay.";
    let column = ("writes", one_line("Writes"), "w", about);
    c.push("writes", column, None, |item| {
        item.writes.as_ref().map(|w| fmt::said(&w.label()))
    });
    let about = "Keeps: how far back the relay held the events that an audit asked for, and under it how long its NIP-11 \
                 document says that it keeps them.";
    let column = ("keeps", one_line("Keeps"), "w", about);
    c.push("keeps.audited_ms", column, None, |item| {
        let keeps = item.keeps.as_ref()?;
        let declared = keeps.declared_label();
        (keeps.audited_ms.is_some() || declared.is_some())
            .then(|| cells::keeps(keeps, declared.as_deref()))
    });
    let about = "Declared by: the authors whose current relay list (NIP-65) names the relay, seen there or not.";
    let head = two_lines("Declared by,", "authors");
    c.push(
        "declared_by",
        ("declared by, authors", head, "num", about),
        None,
        |item| item.declared_by.as_ref().map(|d| fmt::number(d.authors)),
    );
}

/// The columns of what the record has of each relay.
fn record(c: &mut Columns<'_>) {
    let no_other = c.items.iter().find_map(|i| i.seen_on_no_other.as_ref());
    let head = match no_other {
        None => two_lines("On no", "other relay"),
        Some(o) => {
            // every row has this number: the rule of the month is one for all relays
            let among = o.relays_covered.map_or(String::new(), |n| {
                format!("among {} covering", fmt::count(n))
            });
            [format!("On no other relay, {},", o.month), among]
        }
    };
    let about = "On no other relay: the share of the events of the last complete month on the relay that were seen on no \
                 other collected relay, among the relays that covered the month. Kinds that are shown only with a token \
                 are left out.";
    c.push(
        "seen_on_no_other",
        ("on no other relay", head, "num", about),
        None,
        |item| item.seen_on_no_other.as_ref().map(cells::no_other),
    );
    let month = c.items.iter().find_map(|i| i.removals.as_ref());
    let month = month.map_or("last month".to_owned(), |r| r.month.clone());
    let about = "Gone with no cause: the events that the relay did not return to an audit in the month, with no cause in \
                 the record, as a share of the ids that the audit asked for. A removal that the NIPs allow is not here: \
                 the page of the relay has each cause.";
    c.push(
        "removals",
        (
            "gone with no cause",
            two_lines("Gone with no cause,", &month),
            "num",
            about,
        ),
        Some("unexplained_share"),
        |item| item.collected.then(|| cells::gone(item.removals.as_ref())),
    );
    let about = "History: how far back the past of the relay is read, by the date of the events, and whether it goes on. \
                 All of it is all that the relay gave: a relay can drop old events and not say so.";
    c.push(
        "history",
        ("history", one_line("History"), "w", about),
        None,
        |item| {
            item.collected
                .then(|| cells::history(item.history.as_ref()))
        },
    );
}

fn state_of(item: &RelayItem) -> Html {
    let day = |ms: Option<i64>| ms.map(fmt::day_of);
    let why = match item.state {
        RelayState::Dormant if item.state_reason.starts_with("refused") => {
            let since = item.live.as_ref().and_then(|live| live.refused_since_ms);
            Some(day(since).map_or("refused".to_owned(), |day| format!("refused since {day}")))
        }
        // A relay that a user took back is dormant with no failed check.
        RelayState::Dormant
            if item.down_since_ms.is_none() && !item.state_reason.starts_with("down") =>
        {
            None
        }
        RelayState::Dormant => Some(
            day(item.down_since_ms).map_or("down".to_owned(), |day| format!("down since {day}")),
        ),
        _ => None,
    };
    let word = Html::text(match item.state {
        RelayState::Active => "active",
        RelayState::Dormant => "dormant",
        RelayState::Alias => "alias",
        RelayState::Blocked => "blocked",
    });
    match why {
        Some(why) => cells::based(word, fmt::said(&why), None),
        None => word,
    }
}

/// Whether a user unblocked the relay and nothing has checked it since.
fn is_unblocked(item: &RelayItem) -> bool {
    relay_state::waits_for_its_check(
        item.state,
        &item.state_reason,
        item.health,
        item.down_since_ms,
    )
}

/// The first refused round of a run of refusals that goes on.
fn refused_since(item: &RelayItem) -> Option<i64> {
    let live = item
        .live
        .as_ref()
        .filter(|_| item.state == RelayState::Active);
    live.and_then(|live| live.refused_since_ms)
}

/// The health word, or in its place that the relay refuses this installation, from the seventh day of a run on
/// (docs/spec/census.md#refusals), that it was unblocked and waits for its check, or why nothing asks it.
fn health(item: &RelayItem, now_ms: i64) -> Option<Html> {
    if let Some(not_asked) = item.not_asked {
        return Some(state::unknown(not_asked.says(item.network)));
    }
    let health = item.health?;
    let refused = refused_since(item);
    if let Some(since) = refused.filter(|since| relay_state::refuses(*since, now_ms)) {
        let words = format!("refuses this installation since {}", fmt::day_of(since));
        return Some(state::unknown(&words));
    }
    if refused.is_none() && is_unblocked(item) {
        return Some(state::unknown(relay_state::BEING_CHECKED));
    }
    let word = cells::health(health, item.failing);
    let under = match (health, item.failing, item.last_check_ms) {
        (Health::Up, Some(failing), _) => Some(cells::failing(&failing, now_ms)),
        (Health::Unknown, _, Some(at)) if item.state == RelayState::Active => {
            let at = format!("last check at {}", cells::time_of(at, now_ms));
            Some(fmt::said(&at))
        }
        _ => None,
    };
    Some(match under {
        Some(under) => cells::based(word, under, None),
        None => word,
    })
}

/// How long ago the relay was checked, and why that check failed; the pause of a run of refusals under 7 days.
fn last_check(item: &RelayItem, now_ms: i64) -> Option<Html> {
    let at = item.last_check_ms?;
    let ago = cells::age(now_ms - at);
    let reason = item.last_check_reason.as_deref().map(fmt::visible);
    let ago = match reason {
        Some(reason) => cells::joined(&[ago, Html::text(&format!(" · {reason}"))]),
        None => ago,
    };
    let waits = refused_since(item).filter(|since| !relay_state::refuses(*since, now_ms));
    if waits.is_none() {
        return Some(ago);
    }
    let live = item.live.as_ref();
    let until = live
        .and_then(|live| live.next_attempt_ms)
        .filter(|t| *t > now_ms);
    let words = until.map_or("waiting (rate limit)".to_owned(), |until| {
        format!(
            "waiting (rate limit) until {}",
            cells::time_of(until, now_ms)
        )
    });
    Some(cells::based(ago, fmt::said(&words), None))
}

/// One link of the sizes of a page.
struct Size {
    rows: u16,
    href: String,
    is_here: bool,
}

#[derive(Template)]
#[template(path = "relays.html")]
struct ListPage {
    page: Page,
    title: Html,
    answer: Html,
    /// Why this list has no column that a reader may look for.
    notices: Vec<Html>,
    /// The two views of the list.
    views: Html,
    presets: Vec<(&'static str, String)>,
    /// The scope and the filters in force, in words.
    in_force: String,
    filters: Html,
    head: &'static str,
    order: &'static str,
    matching: u64,
    /// This page of the list as a file.
    csv: Option<String>,
    columns: Vec<Column>,
    unsaid: Vec<(&'static str, Vec<&'static str>)>,
    rows: Vec<Row>,
    /// The page that puts relays side by side; `None` for a view with no form.
    compare: Option<&'static str>,
    /// The list with no filter.
    whole: String,
    sizes: Vec<Size>,
    first: Option<String>,
    next: Option<String>,
}

impl ListPage {
    /// `health`: the relays of the scope by health; `None` where no census runs.
    fn new(
        base: Page,
        asked: &Asked,
        doc: &RelaysDoc,
        health: Option<Result<RelayCountsDoc, ReadError>>,
        now_ms: i64,
    ) -> ListPage {
        let context = &base.context;
        let mut notices = notices(asked, context.reader.is_ops());
        let health = match health {
            Some(Err(e)) => {
                notices.push(failed(Some("The relays that are up"), &e));
                None
            }
            Some(Ok(doc)) => Some(doc),
            None => None,
        };
        let is_directory = asked.view == View::Directory;
        let Columns {
            all: columns,
            unsaid,
            ..
        } = columns(&doc.items, asked, now_ms);
        let own = |with: &[(&str, &str)]| asked.address.to(PATH, &["cursor"], with);
        let source = Source {
            sql: sql(asked),
            ..Source::new(&["bb.relay", "bigbrotr.relays/1"], doc.as_of_ms)
                .of_list(context.json(asked.json()))
        };
        let size = |rows: &u16| Size {
            rows: *rows,
            href: own(&[("limit", &rows.to_string())]),
            is_here: *rows == asked.limit,
        };
        // the next page is one of this order, whatever the order of a request that names none
        let next = doc.next.as_deref().map(|next| {
            let order = [("sort", asked.sort()), ("cursor", next)];
            asked.address.to(PATH, &[], &order)
        });
        let is_first = !asked.address.has("cursor");
        ListPage {
            title: Title::at(Place::Relays).into(),
            answer: answer(doc, asked, health.as_ref()),
            notices,
            views: views(asked),
            presets: presets(asked),
            in_force: in_force(asked),
            filters: filters(asked, doc),
            head: asked.name(asked.view),
            order: match asked.filter.sort.unwrap_or_default() {
                Sort::Events30d => "events seen, 30 d",
                Sort::Events => "events seen",
                Sort::Relay => "address",
                Sort::OpenP50Ms => "open time, the shortest first",
                Sort::LastCheckMs => "last check",
                Sort::ReachableShare => "reachable, 30 d",
                Sort::UnexplainedShare => "removed with no cause, last month",
            },
            matching: doc.matching,
            csv: source.csv.clone(),
            rows: doc
                .items
                .iter()
                .map(|item| row(context, item, is_directory))
                .collect(),
            compare: is_directory.then_some(super::compare::PATH),
            whole: PATH.to_owned(),
            sizes: SIZES.iter().map(size).collect(),
            first: (!is_first).then(|| own(&[])),
            next,
            page: Page {
                as_of_ms: Some(doc.as_of_ms),
                numbers: vec![Html::of(&Registry::new(doc, asked))],
                method: columns.iter().map(|c| fmt::said(c.method)).collect(),
                sources: vec![source],
                // the command has no filter on one relay
                cli: asked.filter.url.is_none().then(|| asked.cli()),
                share: Some(Share {
                    path: PATH.to_owned(),
                    description: format!(
                        "{} collected and {} known: does each answer, how fast from here, and what this \
                         installation has from it.",
                        fmt::counted(doc.counts.collected, "relay"),
                        fmt::count(doc.counts.known)
                    ),
                }),
                ..base
            },
            columns,
            unsaid,
        }
    }

    /// The columns that a link sorts by, for a list that has no heads.
    fn sorts(&self) -> Vec<(&'static str, &Sorting)> {
        let sorted = self
            .columns
            .iter()
            .filter_map(|c| Some((c.label, c.sort.as_ref()?)));
        sorted.collect()
    }

    fn cells(&self, row: &usize) -> Vec<(&Column, &Html)> {
        let cells = self
            .columns
            .iter()
            .filter_map(|c| Some((c, c.cells.get(*row)?)));
        cells.collect()
    }

    fn many(&self, n: &u64) -> &'static str {
        if *n == 1 {
            "relay matches"
        } else {
            "relays match"
        }
    }
}

/// `is_directory`: the view for a person who chooses a relay, who sees under its name that it serves direct messages to
/// anyone.
fn row(context: &Context, item: &RelayItem, is_directory: bool) -> Row {
    let whole = relay::whole(&item.url);
    let host = whole.as_ref().map_or(item.url.as_str(), |url| {
        url.as_str()
            .split_once("://")
            .map_or(url.as_str(), |(_, rest)| rest)
    });
    let link = relay::link(context, &item.url);
    let dm = item.dm_without_auth.as_ref().filter(|_| is_directory);
    Row {
        relay: match dm {
            Some(dm) => cells::based(
                link,
                Html::text(DmWithoutAuth::LABEL),
                Some(cells::of_dm(dm)),
            ),
            None => link,
        },
        host: fmt::visible(host),
        url: whole.map(|url| url.as_str().to_owned()),
    }
}

/// How many relays the scope has, and how many of them are up.
fn answer(doc: &RelaysDoc, asked: &Asked, health: Option<&RelayCountsDoc>) -> Html {
    let n = match asked.is_known() {
        true => doc.counts.known,
        false => doc.counts.collected,
    };
    // where nothing is collected, the known relays are all that this installation has
    let by_census =
        !asked.runs(CollectionRole::Collect) && asked.runs(CollectionRole::Census) && n > 0;
    let words = format!(
        "{} {}{}",
        if n == 1 { "relay is" } else { "relays are" },
        asked.scope(),
        if by_census {
            ", checked by the census"
        } else {
            ""
        }
    );
    let also = match health.map(cells::by_health) {
        None | Some([0, 0, 0]) => Vec::new(),
        Some([0, 0, unknown]) => vec![(fmt::number(unknown), cells::NOT_JUDGED.to_owned())],
        Some([up, down, unknown]) => vec![
            (fmt::number(up), "up".to_owned()),
            (
                fmt::number(down),
                format!("down{}", cells::and_not_judged(unknown)),
            ),
        ],
    };
    Answer {
        value: fmt::number(n).into(),
        words: Html::text(&words),
        also,
        ..Answer::default()
    }
    .into()
}

/// The two views, each under the name of its table.
fn views(asked: &Asked) -> Html {
    let view = |view: View| Choice {
        text: asked.name(view).to_owned(),
        // each view has an order of its own
        href: (asked.address).to(PATH, &["cursor", "sort"], &[("view", view.word())]),
        is_here: view == asked.view,
    };
    let views = vec![view(View::Directory), view(View::Collection)];
    Html::of(&Choices {
        groups: vec![("View", views)],
    })
}

/// What the registry has beside the relays of the list, for the closed part "The numbers".
#[derive(Template)]
#[template(path = "relays-registry.html")]
struct Registry {
    collected: String,
    known: String,
    aliases: String,
    /// The list of the aliases, where there are some.
    aliases_at: Option<String>,
    candidates: String,
    paused: String,
    refusing: String,
}

impl Registry {
    fn new(doc: &RelaysDoc, asked: &Asked) -> Registry {
        let c = &doc.counts;
        let on = |relays: u64, addresses: Option<u64>, cdn: Option<u64>| {
            let relays = fmt::counted(relays, "relay");
            match addresses.zip(cdn) {
                Some((n, cdn)) => format!(
                    "{relays} on {} {} and {} CDN {}",
                    fmt::count(n),
                    if n == 1 { "address" } else { "addresses" },
                    fmt::count(cdn),
                    if cdn == 1 { "address" } else { "addresses" }
                ),
                None if asked.runs(CollectionRole::Census) => {
                    format!("{relays}, on addresses that are not checked yet")
                }
                None => format!(
                    "{relays}, on addresses {}",
                    MissingWord::NotMeasured.label()
                ),
            }
        };
        let aliases = Address(vec![
            ("view".to_owned(), "collection".to_owned()),
            ("scope".to_owned(), "known".to_owned()),
            ("state".to_owned(), "alias".to_owned()),
        ]);
        Registry {
            collected: on(
                c.collected,
                c.addresses.collected,
                c.addresses.collected_cdn,
            ),
            known: on(c.known, c.addresses.known, c.addresses.known_cdn),
            aliases: fmt::count(c.aliases),
            aliases_at: (c.aliases > 0).then(|| aliases.to(PATH, &[], &[])),
            candidates: fmt::count(c.candidates),
            paused: fmt::counted(c.paused, "relay"),
            refusing: fmt::counted(c.refusing, "relay"),
        }
    }
}

/// What this installation does not do, with the way to change it for the one who can.
fn notices(asked: &Asked, is_ops: bool) -> Vec<Html> {
    let mut notices = Vec::new();
    if !asked.runs(CollectionRole::Collect) {
        let (lead, line) = if asked.runs(CollectionRole::Census) {
            (
                "Not collected: this installation runs only the census",
                "Collect reads no relay, so no relay is collected. The list opens on the known ones, which the census \
                 checks.",
            )
        } else {
            (
                "Not collected: this installation asks no relay",
                "No role reads or checks a relay here: the known relays are those of the imported data.",
            )
        };
        notices.push((lead, line, Vec::new()));
    }
    if !asked.runs(CollectionRole::Census) {
        notices.push((
            "Health, reach, open time and checks: not measured here",
            "The census does not run, so no relay is checked from here. What was collected stays.",
            is_ops
                .then(|| missing::START_CENSUS.to_owned())
                .into_iter()
                .collect(),
        ));
    }
    let notice = |(lead, line, ways): (&str, &str, Vec<String>)| {
        Notice {
            lead: lead.to_owned(),
            lines: vec![Html::text(line)],
            ways,
            ..Notice::default()
        }
        .into()
    };
    notices.into_iter().map(notice).collect()
}

/// The ready filters, each in the view of the page.
fn presets(asked: &Asked) -> Vec<(&'static str, String)> {
    let view = asked.address.values("view");
    let view = Address(view.map(|v| ("view".to_owned(), v.to_owned())).collect());
    // with no collect nothing new comes, and the list has another number of the events of a relay
    let largest = match asked.runs(CollectionRole::Collect) {
        true => "events_30d",
        false => "events",
    };
    PRESETS
        .iter()
        .chain([&("Largest", "sort", largest)])
        .map(|(words, name, value)| (*words, view.to(PATH, &[], &[(name, value)])))
        .collect()
}

/// The scope and the filters of the request, for a phone, where the filters stand after the list.
fn in_force(asked: &Asked) -> String {
    let mut words = vec![asked.scope().to_owned()];
    for name in [
        "network", "health", "socket", "state", "requires", "writes", "software", "nip", "country",
        "q",
    ] {
        let given = asked.address.values(name).map(fmt::visible);
        words.extend(
            given
                .filter(|value| !value.is_empty())
                .map(|value| match name {
                    "nip" => format!("NIP-{value}"),
                    _ => value.replace(',', ", "),
                }),
        );
    }
    words.join(", ")
}

fn filters(asked: &Asked, doc: &RelaysDoc) -> Html {
    let mut f = Filters::new(&asked.address, PATH, &["cursor"]).two();
    let c = &doc.counts;
    let scopes = [
        ("collected", "collected", Some(c.collected)),
        ("known", "known", Some(c.known)),
    ];
    f.choice("scope", asked.scope(), &scopes);
    if asked.runs(CollectionRole::Collect) {
        f.note(match asked.runs(CollectionRole::Census) {
            true => {
                "Collected: this installation reads its events. Known: these, and those that it only checks."
            }
            false => {
                "Collected: this installation reads its events. Known: these, and those that it has only the \
                 address of."
            }
        });
    }
    if let Some(url) = &asked.filter.url {
        f.only("relay", &url.shown(), url.as_str());
    }
    f.several("network", &NETWORKS);
    if asked.runs(CollectionRole::Census) {
        f.several("health", &HEALTH);
    }
    if !asked.filter.socket.is_empty() {
        f.named("socket", "socket", &[]);
    }
    if asked.is_known() || asked.address.has("state") {
        f.several("state", &STATES);
    }
    f.one("requires", &["auth", "payment"]);
    f.one("software", &SOFTWARE);
    f.named("NIP", "nip", &NIPS);
    if !asked.filter.writes.is_empty() {
        f.named("writes", "writes", &[]);
    }
    for country in &asked.filter.country {
        f.only("country", country, country);
    }
    let own = asked.address.0.iter();
    let is_kept = |(name, _): &&(String, String)| name != "q" && name != "cursor";
    let form = Find {
        kept: own.filter(is_kept).cloned().collect(),
        given: fmt::field(asked.filter.q.as_deref().unwrap_or_default()),
    };
    f.ending(Html::of(&form)).into()
}

/// The form of a part of a host, among the filters. It sends the other ones along.
#[derive(Template)]
#[template(
    source = r#"<dt><label for="f-q">host</label></dt><dd><form class="fq" action="/relays" role="search" aria-label="Find a relay in the list">{% for (name, value) in kept %}<input type="hidden" name="{{ name }}" value="{{ value }}">{% endfor %}<input class="field" id="f-q" name="q" type="search" value="{{ given }}" placeholder="a part of the host" spellcheck="false" autocomplete="off"><button>Find</button></form></dd>"#,
    ext = "html"
)]
struct Find {
    kept: Vec<(String, String)>,
    given: Html,
}

/// The relays of the registry with the state that the page prints; `None` for a list that `bb.relay` does not give.
fn sql(asked: &Asked) -> Option<String> {
    // every field by name: a new filter does not compile before it has its place here
    let RelayFilter {
        scope,
        state: _,
        network: _,
        sort: _,
        health,
        socket,
        nip,
        software,
        requires,
        writes,
        country,
        url,
        q,
    } = &asked.filter;
    // the view has the word of the last judged round, also of a relay that refuses or whose check is too old
    let has_other =
        !(health.is_empty() && socket.is_empty() && writes.is_empty() && country.is_empty())
            || nip.is_some()
            || software.is_some()
            || requires.is_some()
            || url.is_some()
            || q.is_some();
    let collected = *scope != Some(RelayScope::Known);
    // the view has no word on `[collect] relays`, and none on a role that is off
    let is_registry = asked.here.scope == CollectionOf::Registry;
    if has_other || collected && !(is_registry && asked.runs(CollectionRole::Collect)) {
        return None;
    }
    let words = |values: Vec<String>| values.join(", ");
    let of = |name: &str| -> Vec<String> {
        let given = asked
            .address
            .values(name)
            .flat_map(|value| value.split(','));
        given.map(fmt::sql_text).collect()
    };
    // the pseudo relay of an import is no relay of the registry
    let mut conditions = vec!["network != 'import'".to_owned()];
    if collected {
        conditions.push("state = 'active'".to_owned());
    }
    for name in ["state", "network"] {
        let given = of(name);
        if !given.is_empty() {
            conditions.push(format!("{name} IN ({})", words(given)));
        }
    }
    Some(format!(
        "SELECT url, network, state, state_reason\n-- the census copies the states once a round: a later change is not here yet\nFROM bb.relay\nWHERE {}\nORDER BY url",
        conditions.join(" AND ")
    ))
}
