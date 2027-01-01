//! One event: what it says, on which relays it is, who cites it.

use std::collections::BTreeMap;

use bigbrotr_core::num::disk_size;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::Date;
use bigbrotr_core::{Kind, visible_json};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::list::List;
use crate::page::{
    AsOf, Cell, Column, Fact, Line, Message, Order, Page, Part, Post, Role, Section, Series, Sign,
    Step, Table, Text, Where, code, no_data, pairs, quiet, sign, text, whole,
};
use crate::say::{self, Unit};
use crate::things::{self, event, hex32, kind_name, note, pubkey, relay, seconds};
use crate::to::{Place, To};

/// On so many relays or fewer, their table comes before the field.
const FEW: usize = 12;
/// A prose of more characters takes the place beside the facts alone.
const LONG: usize = 1_000;
/// A larger event opens as a file.
const INLINE: u64 = 16 * 1024;

/// The answer of `/v1/event/ID`. `null` is "no data", or a field that this kind does not have; an empty list is "none".
/// Times of this installation end in `_ms` (Unix milliseconds); those that an author wrote are Unix seconds.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Event {
    /// When this was true.
    pub as_of: u64,
    pub event: Signed,
    /// Of the signed JSON, in bytes.
    pub size: u64,
    /// Of the content.
    pub characters: Option<u64>,
    /// Since when the content is not kept here.
    pub content_removed: Option<Removed>,
    /// The names that the pubkeys of this answer give themselves (kind 0).
    pub names: BTreeMap<String, String>,
    /// The state on each relay, always in the same order; the JSON has the number of each state.
    #[serde(serialize_with = "crate::shape::numbers")]
    #[schemars(with = "Option<BTreeMap<State, u64>>")]
    pub copies: Option<Vec<State>>,
    /// The relays that have it or had it. Each relay with its state: `/v1/event/ID/relays`.
    pub relays: Option<List<OnRelay>>,
    pub first_seen: Option<Seen>,
    pub last_seen: Option<Seen>,
    pub relay_list: Option<RelayList>,
    pub deletion_requests: Option<Vec<Request>>,
    pub cited_by: Option<Citations>,
    /// What this event replies to, the event, and the replies, in the order of reading.
    pub thread: Option<List<Reply>>,
    pub replies: Option<u64>,
    /// Of a follow list: the pubkeys that it names.
    pub follows: Option<List<Follow>>,
    /// Of a replaceable or addressable event, the newest first, this one included.
    pub versions: Option<List<Version>>,
    /// When the first version was written.
    pub versions_since: Option<u64>,
    /// Of an event with many versions.
    pub growth: Option<Growth>,
    /// The relays whose NIP-11 document states a limit below the size of the event.
    pub relays_with_lower_limit: Option<u64>,
}

/// The fields of NIP-01. `content` is `null` when it is not kept here.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Signed {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: Option<String>,
    pub sig: String,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Removed {
    pub at: u64,
    /// So long this installation keeps the content of the kind.
    pub kept_days: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Found,
    IdOnly,
    /// The newest version of this replaceable event that the relay has is an older one.
    OlderVersion,
    /// It is a newer one, as the protocol asks.
    NewerVersion,
    NoLongerFound,
    NotFound,
    NotChecked,
}

/// The event on one relay.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct OnRelay {
    pub relay: String,
    pub state: State,
    pub first_seen_ms: Option<i64>,
    pub last_seen_ms: Option<i64>,
    /// For each of the last days whether it was found; `null` for a day without a check.
    pub days: Option<Vec<Option<bool>>>,
    /// The author's relay list names the relay for writing; `null` when the list was not read.
    pub in_relay_list: Option<bool>,
    /// How many versions it has sent.
    pub versions: Option<u64>,
    /// When the version that the relay has was written, where it is not this one.
    pub has_version_of: Option<u64>,
    /// When the relay had the request to delete the event.
    pub deletion_request_ms: Option<i64>,
    /// Every event that the relay has now is newer.
    pub older_than_all: Option<bool>,
    /// The first check that found it, and the ones that changed its state since.
    pub checks: Vec<Check>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Check {
    pub at_ms: i64,
    pub method: Method,
    pub found: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// The relay sent it as it came.
    Live,
    /// Asked for all events of a time.
    Past,
    /// The list of ids of NIP-77.
    Ids,
    /// Asked for this id.
    Id,
    /// Another record said so, and was brought in here.
    Import,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Seen {
    pub relay: String,
    pub at_ms: i64,
}

/// The relays that the author's list (kind 10002) names for writing.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct RelayList {
    pub relays: u64,
    pub found_on: u64,
}

/// A deletion request (kind 5) of the author that names this event, or one for all that the author wrote until then
/// (kind 62).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Request {
    pub id: String,
    pub created_at: u64,
    pub reason: String,
    pub found_on: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Citations {
    pub events: u64,
    pub pubkeys: u64,
    /// The most frequent first.
    pub kinds: Vec<KindCount>,
    /// The first day of `days`, in days since 1970-01-01.
    pub first_day: i64,
    /// Citations by day; `null` for a day without data.
    pub days: Vec<Option<u64>>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct KindCount {
    pub kind: u16,
    pub events: u64,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Reply {
    pub depth: usize,
    pub id: String,
    /// `null` for an event that others name and that was not found.
    pub event: Option<Written>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Written {
    pub pubkey: String,
    pub created_at: u64,
    /// The start of its content.
    pub text: String,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Follow {
    pub pubkey: String,
    /// The relay that the tag names; `null` when it names none.
    pub relay: Option<String>,
    pub last_event: Option<u64>,
    pub follows_back: Option<bool>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Version {
    pub id: String,
    pub created_at: u64,
    /// The relays whose newest version it is.
    pub found_on: Option<u64>,
    pub characters: Option<u64>,
    pub tags: u64,
}

/// How the versions of an event came, by month.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Growth {
    /// The first day of the first month, in days since 1970-01-01.
    pub first_day: i64,
    pub new_versions: Vec<Option<u64>>,
    /// Of the last version of each month.
    pub tags: Vec<Option<u64>>,
    pub new_versions_30_days: u64,
    pub new_versions_30_days_before: u64,
    pub tags_30_days_ago: Option<u64>,
}

impl crate::shape::State for State {
    const ALL: &'static [State] = &ALL;
}

pub const ALL: [State; 7] = [
    State::Found,
    State::IdOnly,
    State::OlderVersion,
    State::NewerVersion,
    State::NoLongerFound,
    State::NotFound,
    State::NotChecked,
];

/// The relay has this event, or another version of it.
const HAVE_ONE: [State; 3] = [State::Found, State::OlderVersion, State::NewerVersion];

impl State {
    /// As in the JSON and in `?state=`.
    pub fn name(self) -> &'static str {
        match self {
            State::Found => "found",
            State::IdOnly => "id_only",
            State::OlderVersion => "older_version",
            State::NewerVersion => "newer_version",
            State::NoLongerFound => "no_longer_found",
            State::NotFound => "not_found",
            State::NotChecked => "not_checked",
        }
    }

    pub(crate) fn sign(self) -> Sign {
        match self {
            State::Found => Sign::Yes,
            State::IdOnly | State::OlderVersion | State::NewerVersion => Sign::Part,
            State::NoLongerFound => Sign::Was,
            State::NotFound => Sign::No,
            State::NotChecked => Sign::Unknown,
        }
    }
}

/// The sections of its page, each with the list of the answer that stands in it.
pub const SECTIONS: &[(&str, &str)] = &[
    ("all-relays", ""),
    ("relays", "relays"),
    ("cited-by", "cited_by.kinds"),
    ("thread", "thread"),
    ("follows", "follows"),
    ("versions", "versions"),
    ("tags", "event.tags"),
    ("signed", ""),
];

pub fn page(e: &Event) -> Page {
    let many = |wanted: &[State]| {
        let states = e.copies.iter().flatten();
        states.filter(|state| wanted.contains(state)).count()
    };
    let has_it = [
        State::Found,
        State::IdOnly,
        State::OlderVersion,
        State::NewerVersion,
        State::NoLongerFound,
    ];
    let is_few = e.copies.is_some() && many(&has_it) <= FEW;
    let is_long = e.characters > u64::try_from(LONG).ok();

    let (mut main, mut beside) = (content(e), vec![Part::Facts(facts(e))]);
    let mut halves = Vec::new();
    if is_few {
        let field = e
            .copies
            .iter()
            .map(|copies| Part::Where(field(e, copies, true)));
        halves.push(Section::new("all-relays", "All relays", field.collect()));
    } else {
        let part = match &e.copies {
            Some(copies) => Part::Where(field(e, copies, is_long)),
            None => Part::Line(vec![text("Relays: "), no_data()]),
        };
        if is_long { &mut beside } else { &mut main }.push(part);
    }
    let found = whole(many(&HAVE_ONE));
    let relays = Section::of("relays", "Relays", "relays", e.relays.as_ref(), |copies| {
        relays(e, &copies.rows)
    });
    let relays = if e.copies.is_some() {
        relays.count(found)
    } else {
        relays
    };
    let relays = Section {
        asked: !is_few,
        ..relays
    };

    let mut rows = vec![vec![Section::first(main), Section::first(beside)]];
    rows.extend(follows(e).map(|section| vec![section]));
    let versions = versions(e);
    let (wide, half) = if e.growth.is_some() {
        (versions, None)
    } else {
        (None, versions)
    };
    rows.extend(wide.map(|section| vec![section]));
    rows.push(vec![relays]);
    halves.extend(
        [thread(e), cited_by(e), half, tags(e), Some(signed(e))]
            .into_iter()
            .flatten(),
    );
    rows.extend(pairs(halves));
    Page {
        to: Place::Event(e.event.id.clone()).into(),
        title: title(e),
        about: about(e),
        as_of: AsOf::Now,
        rows,
        groups: vec![],
    }
}

/// The value of the first tag `name`.
fn tag<'e>(e: &'e Event, name: &str) -> Option<&'e str> {
    let tag = e
        .event
        .tags
        .iter()
        .find(|tag| tag.first().is_some_and(|n| n == name))?;
    tag.get(1).map(String::as_str)
}

/// The name that the author gave to an addressable event, such as an article.
fn own_title(e: &Event) -> Option<&str> {
    let class = Kind(e.event.kind).class();
    let title = tag(e, "title").filter(|title| !title.trim().is_empty());
    title.filter(|_| class == Some(KindClass::Addressable))
}

fn title(e: &Event) -> Line {
    match own_title(e) {
        Some(title) => vec![text(title)],
        None => title_of(&e.names, e.event.kind, &e.event.pubkey, tag(e, "p")),
    }
}

/// `Short text note by Marta Quill`; `to` is the pubkey that an encrypted message names.
pub(crate) fn title_of(names: &things::Names, kind: u16, by: &str, to: Option<&str>) -> Line {
    let kind = Kind(kind);
    let author = || pubkey(names, by);
    if kind.name().is_empty() {
        return vec![text(format!("Event of kind {}", kind.0))];
    }
    let name = kind_name(kind.0);
    match to {
        Some(to) if kind == Kind(4) => {
            vec![
                text(format!("{name} from ")),
                author(),
                text(" to "),
                pubkey(names, to),
            ]
        }
        // a list or a profile is of somebody, a text is by somebody
        _ if kind.class() == Some(KindClass::Replaceable) => {
            vec![text(format!("{name} of ")), author()]
        }
        _ => vec![text(format!("{name} by ")), author()],
    }
}

fn about(e: &Event) -> Line {
    let at = e.event.created_at;
    let mut line = Vec::new();
    if own_title(e).is_some() || Kind(e.event.kind).name().is_empty() {
        line.extend([text("By "), pubkey(&e.names, &e.event.pubkey), text(" · ")]);
    }
    line.push(text(format!(
        "{}, {} · ",
        say::moment(at),
        say::ago(at, e.as_of)
    )));
    line.push(code(note(&e.event.id)));
    line
}

/// What the author wrote, or what stands in its place.
fn content(e: &Event) -> Vec<Part> {
    let mut parts = Vec::new();
    match (&e.event.content, &e.content_removed) {
        (Some(content), _) if content.trim().is_empty() => {}
        (Some(content), _) if Kind(e.event.kind).is_encrypted() => {
            parts.extend([
                Part::Title("Encrypted text".into()),
                Part::Text(Text::Code(content.clone())),
            ]);
        }
        (Some(content), _) if content.starts_with(['{', '[']) => {
            parts.extend([
                Part::Title("Text".into()),
                Part::Text(Text::Code(content.clone())),
            ]);
        }
        (Some(content), _) => parts.push(Part::Text(Text::Prose(content.clone()))),
        (None, Some(removed)) => {
            let kept = say::span(removed.kept_days * 86_400_000);
            let text_ = format!(
                "This installation keeps the text of this kind for {kept}, and the rest of the event for all time."
            );
            parts.push(Part::Message(Message {
                title: "The text is not kept here any more".to_owned(),
                text: text(text_).into(),
                ways: Vec::new(),
                failed: false,
            }));
        }
        (None, None) => parts.push(Part::Line(vec![text("Text: "), no_data()])),
    }
    for request in e.deletion_requests.iter().flatten() {
        let mut line = vec![
            text(format!("{}, by ", say::moment(request.created_at))),
            pubkey(&e.names, &e.event.pubkey),
        ];
        if !request.reason.trim().is_empty() {
            line.push(text(": “"));
            line.push(text(request.reason.clone()));
            line.push(text("”"));
        }
        line.extend([text(". The request: "), event(&request.id)]);
        parts.push(Part::Message(Message {
            title: "Deletion requested".to_owned(),
            text: line,
            ways: Vec::new(),
            failed: false,
        }));
    }
    parts
}

fn field(e: &Event, copies: &[State], small: bool) -> Where {
    let has_versions = Kind(e.event.kind).has_versions();
    let list = |state| Some(copies_in(e, state));
    let found = if has_versions {
        "this version"
    } else {
        "found"
    };
    let parts = [
        ("a newer version", State::NewerVersion),
        ("an older version", State::OlderVersion),
        ("id only", State::IdOnly),
    ];
    // the two that a kind can have, or the one; a sign that no relay has is not explained twice
    let usual = if has_versions {
        State::OlderVersion
    } else {
        State::IdOnly
    };
    let parts = parts
        .into_iter()
        .filter(|(_, state)| *state == usual || copies.contains(state))
        .map(|(name, state)| (Sign::Part, name, list(state)));
    Where {
        relays: copies.iter().map(|state| state.sign()).collect(),
        key: [(Sign::Yes, found, list(State::Found))]
            .into_iter()
            .chain(parts)
            .chain([
                (Sign::Was, "no longer found", list(State::NoLongerFound)),
                (Sign::No, "not found", list(State::NotFound)),
                (Sign::Unknown, "not checked", list(State::NotChecked)),
            ])
            .collect(),
        small,
    }
}

/// The relays on which the event has this state.
fn copies_in(e: &Event, state: State) -> To {
    To::from(Place::Copies(e.event.id.clone())).with("state", state.name())
}

fn facts(e: &Event) -> Vec<Fact> {
    let now = e.as_of;
    let relays = |n| say::many(n, "relay", "relays");
    let number = |state| whole(e.copies.iter().flatten().filter(|s| **s == state).count());
    let mut facts = Vec::new();

    if let Some(follows) = &e.follows {
        facts.push(Fact::of("Follows", follows.total, |n| {
            Fact::number("Follows", n, "pubkey", "pubkeys")
        }));
    }
    let this = number(State::Found);
    let others = number(State::OlderVersion) + number(State::NewerVersion);
    let more = match (number(State::NoLongerFound), others) {
        (_, 1..) => quiet(format!("{} have this version", say::count(this))).into(),
        (gone @ 1.., 0) => quiet(format!("no longer on {}", say::count(gone))).into(),
        (0, 0) => vec![],
    };
    facts.push(match &e.copies {
        Some(_) => {
            let found = this + others;
            if e.follows.is_some() {
                Fact::new("Found on", relays(found))
            } else {
                Fact::number("Found on", found, "relay", "relays")
            }
            .more(more)
        }
        None => Fact::new("Found on", no_data()),
    });
    match &e.deletion_requests {
        Some(requests) => facts.extend(requests.iter().map(|request| {
            let found = quiet(format!("found on {}", relays(request.found_on)));
            Fact::new("Deletion requested", say::minute(request.created_at, now)).more(found)
        })),
        None => facts.push(Fact::new("Deletion requested", no_data())),
    }
    facts.push(match &e.relay_list {
        Some(RelayList { relays: 0, .. }) => Fact::new("Relay list", "none found"),
        Some(list) => Fact::new("In the author’s relay list", relays(list.relays)).more(quiet(
            match list.found_on {
                0 => "on none of them".to_owned(),
                n if n == list.relays => format!("on all {} of them", say::count(n)),
                n => format!("on {} of them", say::count(n)),
            },
        )),
        None => Fact::new("In the author’s relay list", no_data()),
    });
    facts.push(seen("First seen", e.first_seen.as_ref(), |at_ms| {
        after(e, at_ms)
    }));
    facts.push(seen("Last seen", e.last_seen.as_ref(), |at_ms| {
        say::near(seconds(at_ms), now)
    }));
    if let Some(at) = tag(e, "expiration").and_then(|at| at.parse().ok()) {
        let name = if at <= now { "Expired" } else { "Expires" };
        facts.push(Fact::new(name, say::minute(at, now)));
    }
    if let Some(at) = tag(e, "published_at")
        .and_then(|at| at.parse().ok())
        .and_then(say::date)
    {
        facts.push(Fact::new("First published", say::day(at)));
    }
    facts.push(match &e.cited_by {
        Some(cited) if cited.events == 0 => Fact::new("Cited by", "no event"),
        Some(cited) => {
            let events =
                text(say::many(cited.events, "event", "events")).to(To::section("cited-by"));
            Fact::new("Cited by", say::many(cited.pubkeys, "pubkey", "pubkeys")).more(events)
        }
        None => Fact::new("Cited by", no_data()),
    });
    let zaps = e
        .cited_by
        .iter()
        .flat_map(|cited| &cited.kinds)
        .find(|one| one.kind == 9735);
    facts.extend(zaps.map(|zaps| Fact::new("Zaps", say::count(zaps.events))));
    if let Some(versions) = &e.versions {
        let since = e
            .versions_since
            .and_then(say::date)
            .map_or(String::new(), |day| format!("since {}", say::day(day)));
        facts.push(Fact::of("Versions", versions.total, |n| {
            Fact::new("Versions", say::count(n)).more(quiet(since))
        }));
    }
    let characters = e
        .characters
        .map_or_else(no_data, |n| quiet(say::many(n, "character", "characters")));
    if let Some(at) = e
        .content_removed
        .as_ref()
        .and_then(|removed| say::date(removed.at))
    {
        facts.push(
            Fact::new("Text", vec![characters])
                .more(quiet(format!("not kept since {}", say::day(at)))),
        );
    } else if e.size > INLINE {
        let more = match e.relays_with_lower_limit {
            Some(n @ 1..) => quiet(format!("{} with a lower limit", relays(n))).into(),
            _ if e.characters > Some(0) => characters.into(),
            _ => vec![],
        };
        facts.push(Fact::new("Size", disk_size(e.size)).more(more));
    }
    let kind = e.event.kind;
    facts.push(Fact::new("Kind", things::kind(kind)).more(quiet(things::class(kind))));
    facts.push(Fact::new("Id", code(e.event.id.clone())));
    facts
}

fn seen(name: &'static str, seen: Option<&Seen>, words: impl Fn(i64) -> String) -> Fact {
    match seen {
        Some(seen) => {
            Fact::new(name, words(seen.at_ms)).more(vec![quiet("on "), relay(&seen.relay)])
        }
        None => Fact::new(name, no_data()),
    }
}

/// How long after the time in the event something was: `0.8 s after it was written`. An author can write any time.
fn after(e: &Event, at_ms: i64) -> String {
    let written = i64::try_from(e.event.created_at)
        .unwrap_or(i64::MAX)
        .saturating_mul(1000);
    let side = if at_ms < written { "before" } else { "after" };
    format!(
        "{} {side} it was written",
        say::span(at_ms.abs_diff(written))
    )
}

fn relays(e: &Event, copies: &[OnRelay]) -> Vec<Part> {
    let mut parts = vec![Part::Table(on_relays(e, copies))];
    let states = e.copies.iter().flatten();
    let number = |wanted: State| whole(states.clone().filter(|state| **state == wanted).count());
    let way =
        |words: &str, n, to: To| (n > 0).then(|| text(format!("{words} {}", say::count(n))).to(to));
    let all = Place::Copies(e.event.id.clone()).into();
    let ways = [
        way("All", HAVE_ONE.map(number).iter().sum(), all),
        way(
            "Not found on",
            number(State::NotFound),
            copies_in(e, State::NotFound),
        ),
        way(
            "Not checked on",
            number(State::NotChecked),
            copies_in(e, State::NotChecked),
        ),
    ];
    let ways: Line = ways.into_iter().flatten().collect();
    if !ways.is_empty() {
        parts.push(Part::Ways(ways));
    }
    parts
}

/// The page of all its relays, or of those with one state.
pub fn all_relays(e: &Event, state: Option<State>) -> Page {
    let here = match state {
        Some(state) => copies_in(e, state),
        None => Place::Copies(e.event.id.clone()).into(),
    };
    let tabs = e.copies.iter().map(|copies| {
        let tab = |(_, words, to): (Sign, &str, Option<To>)| {
            let to = to?;
            let wanted = to.choices.first().map(|(_, state)| state.as_str());
            let n = copies
                .iter()
                .filter(|one| Some(one.name()) == wanted)
                .count();
            let name = text(say::capital(words));
            if to == here {
                return Some((name, whole(n)));
            }
            (n > 0).then(|| (name.to(to), whole(n)))
        };
        let key = field(e, copies, true).key;
        Part::Tabs(key.into_iter().filter_map(tab).collect())
    });
    let table = e.relays.as_ref().map(|list| {
        let next = list
            .next
            .clone()
            .map(|next| here.clone().with("after", next));
        on_relays(e, &list.rows).pages(list.first, list.total, next)
    });
    let table = table.map_or_else(|| Part::Line(vec![no_data()]), Part::Table);
    let section = Section::new(
        "relays",
        "Relays",
        tabs.into_iter().chain([table]).collect(),
    );
    Page {
        to: here,
        title: title(e),
        about: about(e),
        as_of: AsOf::Now,
        groups: vec![],
        rows: vec![vec![Section {
            list: "relays".to_owned(),
            ..section.open()
        }]],
    }
}

fn on_relays(e: &Event, copies: &[OnRelay]) -> Table {
    let now = e.as_of;
    let is_asked_to_go = e
        .deletion_requests
        .as_ref()
        .is_some_and(|requests| !requests.is_empty());
    let has_versions = Kind(e.event.kind).has_versions();
    let row = |copy: &OnRelay| -> Vec<Cell> {
        let word = match (copy.state, copy.has_version_of) {
            (State::Found, _) if has_versions => "this version".to_owned(),
            (State::Found, _) => "found".to_owned(),
            (State::IdOnly, _) => "id only".to_owned(),
            (State::OlderVersion, None) => "an older version".to_owned(),
            (State::OlderVersion, Some(at)) => {
                format!("an older version, {}", say::near(at, now))
            }
            (State::NewerVersion, None) => "a newer version".to_owned(),
            (State::NewerVersion, Some(at)) => format!("a newer version, {}", say::near(at, now)),
            (State::NoLongerFound, _) => "no longer found".to_owned(),
            (State::NotFound, _) => "not found".to_owned(),
            (State::NotChecked, _) => "not checked".to_owned(),
        };
        let time = |ms: Option<i64>, words: fn(u64, u64) -> String| {
            ms.map_or(String::new(), |ms| words(seconds(ms), now))
        };
        let days = copy.days.iter().flatten().map(|day| match day {
            Some(true) => Sign::Yes,
            Some(false) => Sign::No,
            None => Sign::Unknown,
        });
        let request = match copy.deletion_request_ms {
            Some(ms) => say::minute(seconds(ms), now),
            None if is_asked_to_go => "not found".to_owned(),
            None => String::new(),
        };
        vec![
            relay(&copy.relay).into(),
            sign(copy.state.sign(), word).into(),
            time(copy.first_seen_ms, say::second).into(),
            time(copy.last_seen_ms, say::near).into(),
            time(
                copy.checks
                    .last()
                    .filter(|_| copy.state == State::NotFound)
                    .map(|one| one.at_ms),
                say::near,
            )
            .into(),
            Cell::Signs(days.collect()),
            copy.versions.map_or(String::new(), say::count).into(),
            crate::page::yes(copy.in_relay_list),
            request.into(),
            if copy.older_than_all == Some(true) {
                "older than all that the relay has"
            } else {
                ""
            }
            .into(),
            Cell::Fold(
                "Checks",
                copy.checks.iter().map(|one| check(e, one)).collect(),
            ),
        ]
    };
    let columns = vec![
        Column::new("Relay", Role::Name),
        Column::new("Copy", Role::Main),
        Column::new("First seen", Role::Side).ordered(Order::Up),
        Column::new("Last seen", Role::Side),
        Column::new("Last checked", Role::Side),
        Column::new("By day", Role::Days),
        Column::number("Versions", Role::Less),
        Column::new("In the relay list", Role::Less),
        Column::new("Request on this relay", Role::Side),
        Column::new("What else is known", Role::Text),
        Column::new("", Role::Fold),
    ];
    Table::new(columns, copies.iter().map(row).collect())
}

/// One check of a copy: how it was asked, and what came.
fn check(e: &Event, check: &Check) -> Line {
    let how = match (check.method, check.found) {
        (Method::Live, _) => format!("Came live, {}", after(e, check.at_ms)),
        (Method::Past, true) => "Found among the events of its time".to_owned(),
        (Method::Past, false) => "Not found among the events of its time".to_owned(),
        (Method::Ids, true) => "In the list of ids (NIP-77)".to_owned(),
        (Method::Ids, false) => "Not in the list of ids (NIP-77)".to_owned(),
        (Method::Id, true) => "Found by its id".to_owned(),
        (Method::Id, false) => "Not found by its id".to_owned(),
        (Method::Import, true) => "Found, by an import".to_owned(),
        (Method::Import, false) => "Not found, by an import".to_owned(),
    };
    vec![
        quiet(format!("{} ", say::minute(seconds(check.at_ms), e.as_of))),
        text(how),
    ]
}

/// `None` when nobody replied and the event replies to nothing.
fn thread(e: &Event) -> Option<Section> {
    if e.thread
        .as_ref()
        .is_some_and(|thread| thread.rows.len() < 2)
    {
        return None;
    }
    let section = Section::of("thread", "Thread", "thread", e.thread.as_ref(), |thread| {
        let post = |reply: &Reply| {
            let here = reply.id == e.event.id;
            let Some(event) = &reply.event else {
                let by = vec![text("a reply · no date")];
                let text = vec![sign(Sign::Unknown, "named by others, not found")];
                return Post {
                    depth: reply.depth,
                    by,
                    text,
                    here,
                };
            };
            let when = say::minute(event.created_at, e.as_of);
            let start = text(event.text.clone());
            Post {
                depth: reply.depth,
                by: vec![pubkey(&e.names, &event.pubkey), text(format!(" · {when}"))],
                text: vec![if here {
                    start
                } else {
                    start.to(Place::Event(reply.id.clone()))
                }],
                here,
            }
        };
        let mut parts = vec![Part::Thread(thread.rows.iter().map(post).collect())];
        if let Some(next) = next(e, thread) {
            parts.push(Part::Ways(vec![text("More of the thread").to(next)]));
        }
        parts
    });
    Some(match e.replies {
        Some(replies) => section.count(replies),
        None => section,
    })
}

fn cited_by(e: &Event) -> Option<Section> {
    if e.cited_by.as_ref().is_some_and(|cited| cited.events == 0) {
        return None;
    }
    let section = Section::of(
        "cited-by",
        "Cited by",
        "cited_by.kinds",
        e.cited_by.as_ref(),
        |cited| {
            let kind = |one: &KindCount| {
                let name = kind_name(one.kind);
                let name = if name.is_empty() {
                    format!("Kind {}", one.kind)
                } else {
                    name
                };
                (text(name).to(Place::Kind(one.kind)), one.events)
            };
            let kinds = cited.kinds.iter().map(kind).collect();
            let mut parts = vec![Part::Table(Table::shares(
                ["Kind", "Events"],
                kinds,
                cited.events,
            ))];
            if cited.days.len() > 1 {
                parts.push(Part::Title("By day".into()));
                parts.push(Part::Chart(Series {
                    start: Date::from_days(cited.first_day),
                    step: Step::Day,
                    values: cited
                        .days
                        .iter()
                        .map(|n| n.map(bigbrotr_core::num::float))
                        .collect(),
                    unit: Unit::Count,
                    line: false,
                    open: true,
                }));
            }
            parts
        },
    );
    Some(match &e.cited_by {
        Some(cited) => section.count(cited.events),
        None => section,
    })
}

fn follows(e: &Event) -> Option<Section> {
    let follows = e.follows.as_ref()?;
    let row = |(i, follow): (usize, &Follow)| -> Vec<Cell> {
        let back = match follow.follows_back {
            Some(true) => text("yes"),
            Some(false) => quiet("no"),
            None => no_data(),
        };
        vec![
            pubkey(&e.names, &follow.pubkey).into(),
            say::count(whole(i) + follows.first).into(),
            follow
                .relay
                .as_deref()
                .map_or(vec![], |url| relay(url).into())
                .into(),
            follow
                .last_event
                .map_or_else(no_data, |at| text(say::ago(at, e.as_of)))
                .into(),
            back.into(),
        ]
    };
    let columns = vec![
        Column::new("Pubkey", Role::Name),
        Column::number("No.", Role::Less),
        Column::new("Relay in the tag", Role::Less),
        Column::number("Last event", Role::Main),
        Column::number("Follows back", Role::Side),
    ];
    let table = Table::new(columns, follows.rows.iter().enumerate().map(row).collect());
    let table = table.pages(follows.first, follows.total, next(e, follows));
    let section = Section::of("follows", "Follows", "follows", Some(follows), |_| {
        vec![Part::Table(table)]
    });
    Some(section.count(follows.total))
}

/// The link to the rows behind those of `list`.
fn next<T>(e: &Event, list: &List<T>) -> Option<To> {
    let here = To::from(Place::Event(e.event.id.clone()));
    Some(here.with("after", list.next.clone()?))
}

/// `None` for a kind without versions, and for an event that is the only one.
fn versions(e: &Event) -> Option<Section> {
    if !Kind(e.event.kind).has_versions()
        || matches!(
            &e.versions,
            Some(List {
                total: Some(..2),
                ..
            })
        )
    {
        return None;
    }
    let section = Section::of(
        "versions",
        "Versions",
        "versions",
        e.versions.as_ref(),
        |versions| {
            if let Some(growth) = &e.growth {
                let to = To::from(Place::Event(e.event.id.clone())).with("list", "versions");
                let n = versions.total.map(|n| format!("{} ", say::count(n)));
                let all = text(format!("All {}versions", n.unwrap_or_default())).to(to);
                return vec![over_time(e, growth), Part::Ways(vec![all])];
            }
            let row = |(i, version): (usize, &Version)| -> Vec<Cell> {
                let written = text(say::minute(version.created_at, e.as_of));
                let is_this = version.id == e.event.id;
                // against the one before, which stands in the next row
                let change = |of: fn(&Version) -> Option<u64>| {
                    let before = versions.rows.get(i + 1).and_then(of);
                    let both = of(version).zip(before);
                    both.map_or(String::new(), |(now, before)| say::change(now, before))
                };
                vec![
                    if is_this {
                        written
                    } else {
                        written.to(Place::Event(version.id.clone()))
                    }
                    .into(),
                    match version.found_on {
                        None => no_data(),
                        Some(0) => text("no relay now"),
                        Some(n) => text(say::many(n, "relay", "relays")),
                    }
                    .into(),
                    version
                        .characters
                        .map_or_else(no_data, |n| text(say::count(n)))
                        .into(),
                    change(|v| v.characters).into(),
                    say::count(version.tags).into(),
                    change(|v| Some(v.tags)).into(),
                ]
            };
            let columns = vec![
                Column::new("Written", Role::Name),
                Column::number("Found on", Role::Main),
                Column::number("Characters", Role::Side),
                Column::number("Change", Role::Side),
                Column::number("Tags", Role::Side),
                Column::number("Change", Role::Side),
            ];
            let table = Table::new(columns, versions.rows.iter().enumerate().map(row).collect());
            vec![Part::Table(table.pages(
                versions.first,
                versions.total,
                next(e, versions),
            ))]
        },
    );
    Some(match &e.versions {
        Some(versions) => section.count(versions.total),
        None => section,
    })
}

fn over_time(e: &Event, growth: &Growth) -> Part {
    let row = |name: &str, now: u64, before: Option<u64>, values: &[Option<u64>]| {
        let series = Series {
            start: Date::from_days(growth.first_day),
            step: Step::Month,
            values: values
                .iter()
                .map(|n| n.map(bigbrotr_core::num::float))
                .collect(),
            unit: Unit::Count,
            line: false,
            open: true,
        };
        let change = before.map_or(String::new(), |before| say::change(now, before));
        (vec![text(name)], say::count(now), change, series)
    };
    let (new, before) = (
        growth.new_versions_30_days,
        growth.new_versions_30_days_before,
    );
    Part::Table(Table::over_time(
        "Count",
        vec![
            row(
                "New versions in 30 days",
                new,
                Some(before),
                &growth.new_versions,
            ),
            row(
                "Tags",
                whole(e.event.tags.len()),
                growth.tags_30_days_ago,
                &growth.tags,
            ),
        ],
    ))
}

/// Those of a follow list that are not its follows.
fn tags(e: &Event) -> Option<Section> {
    /// The signed JSON has all of them.
    const SHOWN: usize = 50;
    let is_follow = |tag: &&Vec<String>| tag.first().is_some_and(|name| name == "p");
    let tags = e
        .event
        .tags
        .iter()
        .filter(|tag| e.follows.is_none() || !is_follow(tag));
    let total = tags.clone().count();
    if total == 0 {
        return None;
    }
    let row = |tag: &Vec<String>| -> Vec<Cell> {
        let name = tag.first().map_or("", String::as_str);
        let value = tag.get(1).map_or("", String::as_str);
        let (shown, what) = match name {
            "e" | "q" if hex32(value).is_some() => (
                event(value),
                match tag.get(3).map(String::as_str) {
                    Some("root") => "event, root",
                    Some("reply") => "event, reply",
                    _ => "event",
                },
            ),
            "p" if hex32(value).is_some() => (pubkey(&e.names, value), "pubkey"),
            "t" => (text(value), "hashtag"),
            "client" => (text(value), "client"),
            _ => (text(value), ""),
        };
        // a URL can hold a secret, which the author may say and a link of ours may not
        let is_url = |words: &str| words.contains("://");
        let shown = if matches!(name, "t" | "client") && !is_url(value) {
            shown.to(Place::TagValue(name.to_owned(), value.to_owned()))
        } else {
            shown
        };
        let name = match is_url(name) {
            true => text(name),
            false => text(name).to(Place::Tag(name.to_owned())),
        };
        let value = if value.is_empty() {
            vec![]
        } else {
            vec![shown]
        };
        vec![name.into(), value.into(), quiet_or_empty(what).into()]
    };
    let columns = vec![
        Column::new("Name", Role::Name),
        Column::new("Value", Role::Text),
        Column::new("", Role::Side),
    ];
    let table = Table::new(columns, tags.take(SHOWN).map(row).collect());
    let table = if total > SHOWN {
        table.pages(1, whole(total), None)
    } else {
        table
    };
    let section = Section::of("tags", "Tags", "event.tags", Some(&()), |()| {
        vec![Part::Table(table)]
    });
    Some(section.count(whole(total)))
}

fn quiet_or_empty(words: &str) -> Line {
    if words.is_empty() {
        vec![]
    } else {
        quiet(words).into()
    }
}

fn signed(e: &Event) -> Section {
    let file = To::from(Place::Event(e.event.id.clone()))
        .data()
        .with("format", "signed");
    let part = if e.size > INLINE {
        Part::Line(vec![
            text("Open the file").to(file),
            quiet(format!(" {}", disk_size(e.size))),
        ])
    } else {
        Part::Text(Text::Code(json(&e.event)))
    };
    let note = if e.event.content.is_none() {
        quiet("Without its text.").into()
    } else {
        vec![]
    };
    Section {
        note,
        ..Section::new("signed", "Signed JSON", vec![part])
    }
}

/// The event as its author signed it, one field on a line; without its content when that is not kept.
pub(crate) fn json(event: &Signed) -> String {
    fn field(name: &str, value: &impl Serialize) -> String {
        let value = serde_json::to_string(value).unwrap_or_default();
        format!("\"{name}\":{}", visible_json(&value))
    }
    let mut fields = vec![
        field("id", &event.id),
        field("pubkey", &event.pubkey),
        field("created_at", &event.created_at),
        field("kind", &event.kind),
        field("tags", &event.tags),
    ];
    fields.extend(
        event
            .content
            .as_ref()
            .map(|content| field("content", content)),
    );
    fields.push(field("sig", &event.sig));
    format!("{{{}}}", fields.join(",\n"))
}
