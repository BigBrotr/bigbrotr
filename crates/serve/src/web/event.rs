//! The page of one event (docs/spec/web.md#event): whether it is on the write relays of its author, which relays had
//! it, when and with which proof, and the event as stored. Each block prints one document of the query core.

use std::collections::HashMap;

use askama::Template;
use axum::extract::Path;
use axum::http::Uri;
use axum::response::{IntoResponse, Redirect, Response};
use bigbrotr_core::doc::{
    CollectionRole, EventDoc, EventPresence, EventRelay, GoneByCause, Missing, MissingWord,
    PresenceWord, Proof, RemovalCause, Stored, TransitionState, UnknownByReason, UnknownReason,
};
use bigbrotr_core::nip19::{self, Coordinate, Input};
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::{Time, created_day};
use bigbrotr_core::url::escape;
use bigbrotr_core::{EventId, Kind, Method, PubKey, clock};
use bigbrotr_query::missing::{Part as Origin, Reason};
use bigbrotr_query::{FirstRelays, ReadError};
use serde_json::Value;

use super::blocks::{Answer, First, Notice, Source, Title, or_unread};
use super::chart::{self, Arrival, Frame, Part, Rest, Share as Of, Tables};
use super::fmt::{self, To};
use super::go_on::Go;
use super::head::{Context, Share, Visit};
use super::html::{self, Html};
use super::page::{Page, Place};
use super::person::Person;
use super::relay;
use super::state::{self, Lens};
use crate::http::Problem;
use crate::http::api::events::reference;
use crate::http::api::instant;
use crate::http::params::{self, Params};

pub(super) const PATH: &str = "/events/{id}";

/// The longest content that stands on the page without `content=all`.
const CUT: usize = 4_096;
/// The relays of one list of the page; the page of its relays has them all.
const ROWS: usize = 10;
/// The most tags on the page; the document has them all.
const TAGS: usize = 20;
/// The values of one tag on the page: a tag can have as many as the event has bytes.
const VALUES: usize = 20;
/// The longest signed event that stands on the page without `content=all`, in the bytes of the HTML.
const SIGNED: usize = 12_288;
/// The bytes of the content in the HTML, where a character can take five.
const WRITTEN: usize = 8_192;
/// The items of one page of relays, the most that a page has.
const RELAYS: u16 = 500;
/// The declared write relays on the page beside those that it lists anyway: a list can declare any number.
const DECLARED: usize = 10;

/// `/events/{id}`, and with `presence` the list of its relays with these words.
pub(super) async fn event(
    visit: Visit,
    Path(id): Path<String>,
    uri: Uri,
    mut p: Params,
) -> Result<Response, Problem> {
    let at = p.one("at", instant);
    let words = p.list("presence", params::word::<PresenceWord>);
    let list = (!words.is_empty()).then(|| p.page());
    let whole = p.one("content", |text| {
        (text == "all").then_some(()).ok_or("not all".to_owned())
    });
    let tables = p.one("tables", |text| {
        (text == "open")
            .then_some(Tables::Open)
            .ok_or("not open".to_owned())
    });
    p.done()?;
    let asked = params::part("id", &id, reference)?;
    if let Input::Event(id) = asked {
        // one address for one event
        let query = uri.query().map_or(String::new(), |q| format!("?{q}"));
        let to = format!("/events/{}{query}", nip19::encode(&Input::Hex(id)));
        return Ok(Redirect::permanent(&to).into_response());
    }
    let at_ms = at.map(|t| {
        let ms = t.resolve(bigbrotr_core::time::Axis::Clock, clock::now_ms());
        i64::try_from(ms).unwrap_or(i64::MAX)
    });
    let page = match list {
        Some(page) => super::event_relays::page(&visit, &asked, at_ms, words, &page).await?,
        None => {
            let view = View {
                address: asked,
                is_whole: whole.is_some(),
                tables: tables.unwrap_or_default(),
            };
            Box::pin(one(&visit, at_ms, &view)).await?
        }
    };
    Ok(page.into_response())
}

/// How the reader asked for the event.
struct View {
    address: Input,
    is_whole: bool,
    tables: Tables,
}

async fn one(visit: &Visit, at_ms: Option<i64>, view: &View) -> Result<Html, Problem> {
    let (q, budget) = (visit.query(), visit.budget());
    let found = q.event_found(&view.address, at_ms, budget).await?;
    let author = event_id(&found.doc().event.pubkey).ok_or_else(Problem::internal)?;
    let author = PubKey(author.0);
    // the presence of an event is its one long read: the short ones stand beside it
    let marked = async {
        let doc = q.event_marked(&found).await;
        (doc, q.profile(&author, budget).await)
    };
    let (seen, (marked, profile)) = visit
        .both(
            q.event_seen(&found, Some((&PresenceWord::ALL, RELAYS))),
            marked,
        )
        .await;
    let (doc, unmarked) = match or_unread("The marks, the versions and what cites it", marked)? {
        Ok(doc) => (doc, None),
        Err(unread) => {
            let mut doc = found.doc().clone();
            lacks(&mut doc, &["versions", "marks", "references"], unread.word);
            (doc, Some(unread.notice))
        }
    };
    let (doc, seen, unseen) = match or_unread("The relays that had it", seen)? {
        Ok(seen) => {
            let (doc, seen) = seen.complete(doc);
            (doc, Some(seen), None)
        }
        Err(unread) => {
            let mut doc = doc;
            lacks(
                &mut doc,
                &["sightings", "presence", "write_relays"],
                unread.word,
            );
            (doc, None, Some(unread.notice))
        }
    };
    let seen_on = seen.as_ref().map_or(&[][..], |seen| &seen.items);
    let ends_unseen = seen_on.last().is_some_and(|i| i.sightings.is_empty());
    let declared = seen.as_ref().map(declared).unwrap_or_default();
    let profile = or_unread("The names of its author", profile)?;
    let known = profile.as_ref().ok().and_then(Option::as_ref);
    let person = Person::of(&doc.event.pubkey, known).ok_or_else(Problem::internal)?;
    let person = Person {
        is_unread: profile.is_err(),
        ..person
    };
    let as_of_ms = q.data_time().await?;
    let (as_of_ms, unrecorded) = match (&doc.presence, unseen) {
        // the presence stands at the W of live, or at the instant of the reader: history can be behind it
        (Some(p), _) => (
            as_of_ms.min(p.at_ms),
            (p.counts.relays == 0).then(uncounted),
        ),
        (None, Some(unseen)) => (as_of_ms, Some(unseen)),
        (None, None) => (as_of_ms, Some(unrecorded(visit, &doc).await?)),
    };
    let roles = q.collection().await?.roles;
    let known = Beside {
        reads: roles.contains(&CollectionRole::Collect),
        seen: seen_on,
        is_all: !seen.as_ref().is_some_and(|seen| seen.has_more) || ends_unseen,
        declared: &declared,
        person: &person,
        unrecorded,
        as_of_ms,
    };
    let mut page = EventPage::new(
        visit.page(String::new()).going_on(&[
            Go::Thing("/authors/{pubkey}", person.path(), "Its author"),
            Go::Thing(
                "/kinds/{kind}",
                format!("/kinds/{}", doc.event.kind),
                "Its kind",
            ),
        ]),
        &doc,
        view,
        known,
    );
    // whether a newer version replaced it is not known then
    page.notice = unmarked.or(page.notice);
    Ok(Html::of(&page))
}

/// Writes that the parts `fields` of `doc` were not read.
fn lacks(doc: &mut EventDoc, fields: &[&str], word: MissingWord) {
    let fields = fields.iter().map(|field| ((*field).to_owned(), word));
    doc.missing.0.extend(fields);
}

/// What the page knows beside the document of the event.
struct Beside<'a> {
    /// This installation reads relays, so one can be without the event.
    reads: bool,
    seen: &'a [EventRelay],
    /// Whether `seen` has every relay with a sighting.
    is_all: bool,
    declared: &'a Declared,
    person: &'a Person,
    /// Why no number says which relays had it.
    unrecorded: Option<Html>,
    as_of_ms: i64,
}

pub(super) fn event_id(hex: &str) -> Option<EventId> {
    match nip19::decode(hex) {
        Ok(Input::Hex(id)) => Some(id),
        _ => None,
    }
}

/// The instant of a document as the bound of the next read, so that the blocks of one page speak of one instant.
pub(super) fn same_instant(at_ms: i64) -> Option<Time> {
    u64::try_from(at_ms).ok().map(Time::At)
}

/// The declared write relays of the author that the page names.
#[derive(Default)]
struct Declared {
    relays: Vec<Named>,
    /// How many more the list declares.
    more: usize,
}

/// A declared relay with its item. A relay that the reader gets no item of has its URL from a tag of the list, so its
/// secret path is written here as `/…`, in the documents it is so already.
struct Named {
    relay: String,
    item: Option<EventRelay>,
    is_secret: bool,
}

/// The declared relays of `seen`, each once: two addresses of one relay are one relay.
fn declared(seen: &FirstRelays) -> Declared {
    let mut declared = Declared::default();
    let mut beside = 0;
    for (url, item) in &seen.declared {
        let is_listed = |item: &EventRelay| seen.items.iter().any(|i| i.relay == item.relay);
        if !item.as_ref().is_some_and(is_listed) {
            if beside == DECLARED {
                declared.more += 1;
                continue;
            }
            beside += 1;
        }
        let relay = item
            .as_ref()
            .map_or_else(|| url.shown(), |item| item.relay.clone());
        let known = |named: &Named| item.is_some() && named.relay == relay;
        if !declared.relays.iter().any(known) {
            declared.relays.push(Named {
                relay,
                item: item.clone(),
                is_secret: url.secret_path(),
            });
        }
    }
    declared
}

/// The word of a presence that the record can have, and that was not read this time.
fn not_read(doc: &EventDoc) -> Option<MissingWord> {
    let word = state::word("presence", &doc.missing);
    word.filter(|word| matches!(word, MissingWord::OverBudget | MissingWord::NotRead))
}

/// Why the document has no presence.
async fn unrecorded(visit: &Visit, doc: &EventDoc) -> Result<Html, ReadError> {
    let word = doc.missing.0.iter().find(|(field, _)| field == "presence");
    let word = word.map_or(bigbrotr_core::doc::MissingWord::NotRecorded, |(_, w)| *w);
    let here = visit.query().collection().await?;
    let why = visit.context().why(word, Origin::Record, &here);
    Ok(state::block(Some("The relays that had it"), word, &why))
}

/// In the place of `0 of 0 relays`: collect has read no relay, and the import that brought the event names none.
fn uncounted() -> Html {
    let text = "this installation has read no relay up to this instant, and no import names one that had it";
    let why = Reason {
        text: text.to_owned(),
        fix: None,
    };
    state::block(
        Some("The relays that had it"),
        MissingWord::NotRecorded,
        &why,
    )
}

/// The presence that has a relay to count.
fn with_relays(doc: &EventDoc) -> Option<&EventPresence> {
    doc.presence.as_ref().filter(|p| p.counts.relays > 0)
}

/// `served 24`, a part of the line of the presence: its lens, its words, its count, the list of these relays.
pub(super) struct Counted {
    lens: Lens,
    words: &'static str,
    count: u64,
    link: Option<String>,
}

impl Counted {
    fn state(&self) -> Html {
        state::words(self.lens, self.words)
    }
}

/// The words of an `unknown` (docs/spec/web.md#event).
pub(super) fn reason(reason: UnknownReason) -> &'static str {
    match reason {
        UnknownReason::NotAsked => "not asked",
        UnknownReason::Refused => "refused",
        UnknownReason::NotProvable => "not provable",
        UnknownReason::RestrictedKind => "private kind",
        UnknownReason::Removed => "removed here",
    }
}

/// The reasons of the summary, each with its count, in the order of the line.
pub(super) fn reasons(by: &UnknownByReason) -> [(UnknownReason, u64); 5] {
    [
        (UnknownReason::NotAsked, by.not_asked),
        (UnknownReason::Refused, by.refused),
        (UnknownReason::NotProvable, by.not_provable),
        (UnknownReason::RestrictedKind, by.restricted_kind),
        (UnknownReason::Removed, by.removed),
    ]
}

/// A presence word beside its lens.
pub(super) fn word(presence: PresenceWord) -> Html {
    let lens = match presence {
        PresenceWord::Served => Lens::Ok,
        PresenceWord::Announced => Lens::Open,
        PresenceWord::Absent => Lens::None,
        PresenceWord::Unknown => Lens::Unknown,
    };
    state::lens(lens, presence.as_str())
}

/// The removal cause of a `gone`, in words.
pub(super) fn cause(cause: Option<RemovalCause>) -> Html {
    #[derive(Template)]
    #[template(
        source = "<code>{{ cause }}</code>{% if is_open %}: no cause in the record{% endif %}",
        ext = "html"
    )]
    struct Cause {
        cause: &'static str,
        is_open: bool,
    }
    let (cause, is_open) = match cause {
        None => return Html::text("–"),
        Some(RemovalCause::Retention) => ("retention", false),
        Some(RemovalCause::Superseded) => ("superseded", false),
        Some(RemovalCause::Deleted) => ("deleted", false),
        Some(RemovalCause::Expired) => ("expired", false),
        Some(RemovalCause::Unexplained) => ("unexplained", true),
    };
    Html::of(&Cause { cause, is_open })
}

/// A sighting of the table "Seen on", one row for each relay and method.
struct Sighted {
    relay: Html,
    word: Html,
    method: String,
    /// The import run, for a sighting that this installation did not make.
    import_id: Option<u16>,
    first_seen: Html,
    after: Html,
    later: Html,
    session: Option<u64>,
}

fn sighted(context: &Context, seen: &[EventRelay]) -> First<Sighted> {
    let had = |item: &&EventRelay| {
        matches!(
            item.presence,
            PresenceWord::Served | PresenceWord::Announced
        )
    };
    let mut rows = Vec::new();
    for item in seen.iter().filter(had) {
        let last = item.transitions.last();
        for s in &item.sightings {
            rows.push(Sighted {
                relay: relay::link(context, &item.relay),
                word: word(item.presence),
                method: fmt::way(s.method, s.access),
                import_id: s.import_id,
                first_seen: Html::text(&fmt::moment(s.first_seen_ms, To::Milli)),
                after: match (s.delay_ms, s.method) {
                    (Some(ms), _) if is_ahead(ms) => ahead(ms, "before its date"),
                    (Some(ms), _) => fmt::quantities(&fmt::delay(ms)),
                    (None, Method::Req) => Html::text("found by history"),
                    (None, Method::Neg) => Html::text("listed by NIP-77"),
                    (None, _) => Html::text("–"),
                },
                later: last.map_or_else(|| Html::text("–"), |t| later(t.change, t.at_ms)),
                session: s.session,
            });
        }
    }
    First::of(rows.into_iter(), ROWS, |row| row.relay.as_str().len())
}

/// Whether an event that came `ms` after its date came before it: more than two clocks differ.
fn is_ahead(ms: i64) -> bool {
    ms <= -2_000
}

/// `59 min 58 s before its date`, of a delay that `is_ahead`.
fn ahead(ms: i64, words: &str) -> Html {
    #[derive(Template)]
    #[template(source = "{{ time }} {{ words }}", ext = "html")]
    struct Ahead<'a> {
        time: Html,
        words: &'a str,
    }
    let time = fmt::quantities(&fmt::delay(ms.saturating_neg()));
    Html::of(&Ahead { time, words })
}

/// The last `gone` or `back` of a relay, as stored.
fn later(change: TransitionState, at_ms: i64) -> Html {
    #[derive(Template)]
    #[template(source = "<code>{{ change }}</code> {{ at }}", ext = "html")]
    struct Later {
        change: &'static str,
        at: Html,
    }
    let change = match change {
        TransitionState::Gone => "gone",
        TransitionState::Back => "back",
    };
    let at = fmt::instant(at_ms, To::Minute);
    Html::of(&Later { change, at })
}

/// A relay that had the event and did not return it to a later audit.
struct Gone {
    relay: Html,
    served: Html,
    at: Html,
    session: u64,
    /// What the audit wrote: a `gone` of this event, or a horizon that it is below.
    change: &'static str,
    cause: Html,
}

fn gone(context: &Context, seen: &[EventRelay]) -> First<Gone> {
    let rows = seen.iter().filter_map(|item| {
        let (at_ms, session, change, why) = match item.proof.as_ref()? {
            Proof::Transition(t) => (t.at_ms, t.session, "gone", t.cause),
            Proof::Retention(r) => (r.at_ms, r.session, "horizon", Some(RemovalCause::Retention)),
            Proof::Session(_) => return None,
        };
        Some(Gone {
            relay: relay::link(context, &item.relay),
            served: Html::text(&fmt::moment(item.first_seen_ms?, To::Milli)),
            at: Html::text(&fmt::moment(at_ms, To::Minute)),
            session,
            change,
            cause: cause(why),
        })
    });
    let rows: Vec<Gone> = rows.collect();
    First::of(rows.into_iter(), ROWS, |row| row.relay.as_str().len())
}

/// A write relay of the author with the word of the event there.
struct Write {
    relay: Html,
    word: Html,
    /// `not asked`, for the first line of the page.
    said: Html,
    proof: Html,
    presence: PresenceWord,
}

impl Write {
    fn is_served(&self) -> bool {
        self.presence == PresenceWord::Served
    }

    /// The word of the relay without its own date; of an unknown one the reason.
    fn words(&self) -> &Html {
        match self.presence {
            PresenceWord::Unknown => &self.said,
            _ => &self.word,
        }
    }
}

/// The write relays of which the first line of the page says the same words.
struct Off<'a> {
    words: &'a Html,
    relays: Vec<&'a Write>,
}

/// The words behind a write relay: how it is known.
#[derive(Template)]
#[template(
    source = r#"{%- match proof -%}
{%- when Known::Seen(at, way) %}first seen {{ at }}, {{ way }}
{%- when Known::Absent(at) %}absent as of {{ at }}
{%- when Known::Not(words) %}{{ words }}
{%- endmatch -%}"#,
    ext = "html"
)]
struct Proved {
    proof: Known,
}

enum Known {
    Seen(Html, String),
    Absent(Html),
    Not(&'static str),
}

fn write(context: &Context, named: &Named) -> Write {
    let item = named.item.as_ref();
    let presence = item.as_ref().map_or(PresenceWord::Unknown, |i| i.presence);
    let absent_ms = item.as_ref().and_then(|i| i.absent_as_of_ms);
    let first = item.as_ref().and_then(|i| i.sightings.first());
    let why = match item {
        // one answer for a secret URL, whether this installation collects the relay or not
        None if named.is_secret => "not said, because its path can be a secret",
        // it is no relay of the registry, or collect has not read it up to that time
        None => "not read by this installation",
        Some(item) => item.reason.map_or("", reason),
    };
    let (said, proof) = match (presence, absent_ms, first) {
        (PresenceWord::Absent, Some(ms), _) => (
            absent_as_of(ms),
            Known::Absent(fmt::instant(ms, To::Minute)),
        ),
        (PresenceWord::Served | PresenceWord::Announced, _, Some(s)) => (
            word(presence),
            Known::Seen(
                fmt::instant(s.first_seen_ms, To::Milli),
                fmt::way(s.method, s.access),
            ),
        ),
        _ => (state::words(Lens::Unknown, why), Known::Not(why)),
    };
    Write {
        relay: match named.item {
            Some(_) => relay::link(context, &named.relay),
            // no page has this relay
            None => relay::name(&named.relay),
        },
        word: word(presence),
        said,
        proof: Html::of(&Proved { proof }),
        presence,
    }
}

/// `absent as of 2026-12-01`: each relay has its own date.
fn absent_as_of(ms: i64) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{{ word }} as of <span class="d nowrap">{{ day }}</span>"#,
        ext = "html"
    )]
    struct AsOf {
        word: Html,
        day: String,
    }
    Html::of(&AsOf {
        word: state::words(Lens::None, "absent"),
        day: fmt::day_of(ms),
    })
}

/// What the author asked, and what the relays did since.
struct Request {
    words: &'static str,
    kind: u16,
    id: Html,
    path: String,
    at: Html,
    /// The relays that had the event: not returned when asked after the request, still served, still announced, not known
    /// since. `None`: no relay had it, nothing says it, or the page does not have them all.
    since: Option<[u64; 4]>,
}

fn requests(doc: &EventDoc, seen: &[EventRelay], is_all: bool) -> Vec<Request> {
    let given = [
        (&doc.deletion_request, "delete this event", 5),
        (&doc.vanish_request, "vanish", 62),
    ];
    let requests = given.into_iter().filter_map(|(request, words, kind)| {
        let request = request.as_ref()?;
        let ms = i64::try_from(request.created_at).map_or(i64::MAX, |s| s.saturating_mul(1000));
        Some(Request {
            words,
            kind,
            id: fmt::short_id(&request.id),
            path: format!("/events/{}", request.id),
            at: fmt::created_at(request.created_at),
            since: is_all
                .then(|| since(seen, ms))
                .filter(|counts| *counts != [0; 4]),
        })
    });
    requests.collect()
}

/// The relays with a sighting, by what the record says of them after `ms`. A relay that gave the event since, and after its
/// last removal, still served it; one that gave its id alone still announced it.
fn since(seen: &[EventRelay], ms: i64) -> [u64; 4] {
    let mut counts = [0; 4];
    for item in seen.iter().filter(|item| !item.sightings.is_empty()) {
        // It can have dropped the event for a request that came while the audit ran (docs/spec/data.md#two-times).
        let ended_ms = match item.proof.as_ref() {
            Some(Proof::Transition(gone)) => Some(gone.ended_ms),
            Some(Proof::Retention(below)) => Some(below.ended_ms),
            Some(Proof::Session(_)) | None => item.absent_as_of_ms,
        };
        let is_lost = ended_ms.is_some_and(|ended_ms| ended_ms >= ms);
        let lost = item
            .transitions
            .iter()
            .rfind(|t| t.change == TransitionState::Gone);
        // A back ends each removal of an audit that began before its own session ended.
        let backs = item.transitions.iter();
        let backs = backs.map(|t| (t.at_ms, t.ended_ms, t.method));
        let given = item.sightings.iter();
        let given = given.map(|s| (s.first_seen_ms, s.first_seen_ms, Some(s.method)));
        let methods = backs.chain(given).filter(|(at_ms, ended_ms, _)| {
            *at_ms >= ms && lost.is_none_or(|gone| *ended_ms > gone.at_ms)
        });
        let methods: Vec<Method> = methods.filter_map(|(.., method)| method).collect();
        let place = match item.presence {
            PresenceWord::Absent if is_lost => 0,
            PresenceWord::Absent | PresenceWord::Unknown => 3,
            _ if methods.iter().any(|method| *method != Method::Neg) => 1,
            _ if !methods.is_empty() => 2,
            _ => 3,
        };
        if let Some(count) = counts.get_mut(place) {
            *count += 1;
        }
    }
    counts
}

/// A tag as the table prints it.
struct Tag {
    at: usize,
    name: String,
    values: Vec<Html>,
    /// How many more the tag has.
    more: usize,
}

fn tags(tags: &[Vec<String>]) -> First<Tag> {
    let one = |(at, tag): (usize, &Vec<String>)| Tag {
        at,
        name: tag_name(tag),
        values: tag
            .iter()
            .skip(1)
            .take(VALUES)
            .map(|value| tag_value(value))
            .collect(),
        more: tag.len().saturating_sub(1 + VALUES),
    };
    First::of(tags.iter().enumerate().map(one), TAGS, |tag| {
        tag.values.iter().map(|value| value.as_str().len()).sum()
    })
}

/// A value of a tag: an id in its two halves, a long text cut.
fn tag_value(value: &str) -> Html {
    let is_id = value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit());
    if is_id {
        return fmt::whole_id(value);
    }
    match cut(value, 256) {
        Some(head) => Html::text(&format!("{}…", fmt::visible(head))),
        None => Html::text(&fmt::visible(value)),
    }
}

/// The first `bytes` bytes of `text`, down to a whole character; `None` for a text that is not longer.
pub(super) fn cut(text: &str, bytes: usize) -> Option<&str> {
    (text.len() > bytes)
        .then(|| text.get(..text.floor_char_boundary(bytes)))
        .flatten()
}

/// The name of a tag, a long one cut.
fn tag_name(tag: &[String]) -> String {
    let name = tag.first().map_or("", String::as_str);
    match cut(name, 32) {
        Some(head) => format!("{}…", fmt::visible(head)),
        None => fmt::visible(name),
    }
}

/// `t ×2`, the names of the tags of an event and how often each stands there.
fn tag_names(tags: &[Vec<String>]) -> Vec<(String, u64)> {
    let mut names: Vec<(String, u64)> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for tag in tags {
        let place = *places.entry(tag_name(tag)).or_insert_with_key(|name| {
            names.push((name.clone(), 0));
            names.len() - 1
        });
        if let Some((_, n)) = names.get_mut(place) {
            *n += 1;
        }
    }
    names
}

/// The content on the page.
enum Content {
    /// Not stored: why.
    Not(&'static str),
    Encrypted,
    Empty,
    Text {
        /// The text, and whether each part is a link, which stands there as words.
        parts: Vec<(String, bool)>,
        /// The bytes that the page leaves out.
        is_cut: bool,
    },
}

/// The bytes of the parts of a content in the HTML.
fn written(parts: &[(String, bool)]) -> usize {
    const LINK: usize = r#"<span class="ln"></span>"#.len();
    let of = |(text, is_link): &(String, bool)| html::bytes(text) + if *is_link { LINK } else { 0 };
    parts.iter().map(of).sum()
}

fn content(doc: &EventDoc, is_whole: bool) -> Content {
    let Some(text) = &doc.event.content else {
        return match doc.marks.deletion_requested {
            _ if Kind(doc.event.kind).is_encrypted() => Content::Encrypted,
            Some(true) => Content::Not("the author asked to delete this event"),
            _ => Content::Not(""),
        };
    };
    if text.is_empty() {
        return Content::Empty;
    }
    let mut head = cut(text, CUT).filter(|_| !is_whole).unwrap_or(text);
    let mut parts = links(&fmt::visible(head));
    while !is_whole && written(&parts) > WRITTEN {
        head = cut(head, head.len() / 2).unwrap_or(head);
        parts = links(&fmt::visible(head));
    }
    Content::Text {
        parts,
        is_cut: head.len() < text.len(),
    }
}

/// `text` in its order, cut around each `http://` and `https://` address.
fn links(text: &str) -> Vec<(String, bool)> {
    let mut parts = Vec::new();
    let mut rest = text;
    // one pass: a search for each scheme would read the whole rest at each address when the text has only the other
    for (at, _) in text.match_indices("http") {
        let start = at.checked_sub(text.len() - rest.len());
        let Some((before, link)) = start.and_then(|start| rest.split_at_checked(start)) else {
            // inside the address before
            continue;
        };
        if !link.starts_with("https://") && !link.starts_with("http://") {
            continue;
        }
        let end = link.find(char::is_whitespace).unwrap_or(link.len());
        let (link, after) = link.split_at(end);
        parts.extend((!before.is_empty()).then(|| (before.to_owned(), false)));
        parts.push((link.to_owned(), true));
        rest = after;
    }
    parts.extend((!rest.is_empty()).then(|| (rest.to_owned(), false)));
    parts
}

/// The fields of the event as stored, in the order of NIP-01, one tag a line: a copy of it is the event again.
fn signed(doc: &EventDoc) -> String {
    let event = &doc.event;
    let text = |value: &str| Value::from(value).to_string();
    let mut fields = vec![
        ("id", text(&event.id)),
        ("pubkey", text(&event.pubkey)),
        ("created_at", event.created_at.to_string()),
        ("kind", event.kind.to_string()),
    ];
    if let Some(tags) = &event.tags {
        let row = |tag: &Vec<String>| {
            let values: Vec<String> = tag.iter().map(|value| text(value)).collect();
            format!("\n    [{}]", values.join(", "))
        };
        let rows: Vec<String> = tags.iter().map(row).collect();
        let end = if rows.is_empty() { "" } else { "\n  " };
        fields.push(("tags", format!("[{}{end}]", rows.join(","))));
    }
    fields.extend(event.content.iter().map(|c| ("content", text(c))));
    fields.extend(event.sig.iter().map(|s| ("sig", text(s))));
    let lines: Vec<String> = fields
        .iter()
        .map(|(name, value)| format!("  \"{name}\": {value}"))
        .collect();
    fmt::visible_json(&format!("{{\n{}\n}}", lines.join(",\n")))
}

/// The coordinate of an event of a replaceable or addressable kind.
fn coordinate(doc: &EventDoc) -> Option<String> {
    let kind = Kind(doc.event.kind);
    let d = match kind.class()? {
        KindClass::Replaceable => "",
        KindClass::Addressable => {
            let tags = doc.event.tags.as_ref()?;
            let d = tags.iter().find(|t| t.first().is_some_and(|n| n == "d"))?;
            d.get(1).map_or("", String::as_str)
        }
        _ => return None,
    };
    let pubkey = PubKey(event_id(&doc.event.pubkey)?.0);
    Some(nip19::encode(&Input::Address(Coordinate {
        kind,
        pubkey,
        d: d.to_owned(),
    })))
}

enum FirstLive {
    After(Html),
    /// The event says a later time than its arrival.
    Before(Html),
    /// Never: a relay gave it when this installation asked for the past.
    Found,
    /// Never: it is here only from an import.
    Imported,
}

#[derive(Template)]
#[template(path = "event.html")]
struct EventPage<'a> {
    page: Page,
    title: Html,
    answer: Option<Html>,
    doc: &'a EventDoc,
    /// `/events/<hex>`, before the parameters.
    path: String,
    person: &'a Person,
    kind: Kind,
    notice: Option<Html>,
    /// Why the page has no word on the relays.
    unrecorded: Option<Html>,
    line: Vec<Counted>,
    meter: Html,
    writes: Vec<Write>,
    /// The write relays that the page does not name.
    more_writes: usize,
    /// The way it came, where no relay gave it live after its date.
    came: Option<FirstLive>,
    requests: Vec<Request>,
    content: Content,
    tags: First<Tag>,
    tag_names: Vec<(String, u64)>,
    timeline: Option<Html>,
    sighted: First<Sighted>,
    gone: First<Gone>,
    /// The document of the event, where this serve answers it.
    json: Option<String>,
    /// The relays of `presence.gone`, also those that `gone` does not have.
    gone_count: u64,
    /// Empty when it is long and the reader did not ask for all of it.
    signed: String,
}

impl<'a> EventPage<'a> {
    /// The page over `base`, the frame of its reader.
    fn new(base: Page, doc: &'a EventDoc, view: &View, known: Beside<'a>) -> EventPage<'a> {
        let (seen, declared, as_of_ms) = (known.seen, known.declared, known.as_of_ms);
        let id = &doc.event.id;
        let path = format!("/events/{id}");
        let kind = Kind(doc.event.kind);
        let context = base.context.clone();
        let json = context.json(format!("/v1/events/{id}"));
        let relays_json = context.json(format!("/v1/events/{id}/relays"));
        let at = doc.presence.as_ref().map_or(as_of_ms, |p| p.at_ms);
        let relays_sql = format!("SELECT * FROM bb.sightings_of(id = '{id}') ORDER BY first_seen");
        let of_relays = Source {
            json: relays_json
                .as_ref()
                .map(|json| format!("{json}?presence=served,announced")),
            sql: Some(relays_sql),
            as_of: Some(fmt::instant(at, To::Second)),
            ..Source::new(&["bb.sightings_of", "bb.presence_of"], at)
        };
        let of_event = Source {
            json: json.clone(),
            sql: Some(format!("SELECT * FROM bb.event_by_id(id = '{id}')")),
            ..Source::new(&["bb.event_by_id"], as_of_ms)
        };
        let arrivals: Vec<Arrival<'_>> = seen
            .iter()
            .flat_map(|item| item.sightings.iter().map(move |s| (item, s)))
            .map(|(item, s)| Arrival {
                relay: &item.relay,
                presence: item.presence.as_str(),
                method: s.method,
                way: fmt::way(s.method, s.access),
                first_seen_ms: s.first_seen_ms,
                delay_ms: s.delay_ms,
            })
            .collect();
        let frame = Frame {
            id: "timeline",
            what: "When each relay had it first",
            is_narrow: false,
        };
        // with one live sighting there is nothing to compare: its time stands in the answer and in the row of its relay; and
        // the axis is the time after the date, which has no place for a time before it
        let live: Vec<i64> = arrivals.iter().filter_map(|a| a.delay_ms).collect();
        let is_drawn = live.len() > 1 && !live.iter().any(|ms| is_ahead(*ms));
        let timeline = is_drawn.then(|| {
            let rest = Rest {
                is_unread: !known.is_all,
                json: relays_json.as_deref(),
            };
            chart::timeline(&frame, doc.event.created_at, &arrivals, rest)
        });
        let first_live = doc.sightings.map(|s| match s.first_live_ms {
            None if s.by_method.req + s.by_method.neg > 0 => FirstLive::Found,
            None => FirstLive::Imported,
            Some(ms) => {
                let created = i64::try_from(doc.event.created_at).unwrap_or(i64::MAX);
                match ms.saturating_sub(created.saturating_mul(1000)) {
                    ms if is_ahead(ms) => FirstLive::Before(ahead(ms, "after we first saw it")),
                    ms => FirstLive::After(fmt::quantities(&fmt::delay(ms))),
                }
            }
        });
        let content = content(doc, view.is_whole);
        let is_cut = matches!(content, Content::Text { is_cut: true, .. });
        let signed = Some(signed(doc))
            .filter(|text| !is_cut && (view.is_whole || html::bytes(text) <= SIGNED));
        let gone = gone(&context, seen);
        let counted = doc.presence.as_ref().map_or(0, |p| p.counts.gone);
        let event_tags = doc.event.tags.as_deref().unwrap_or_default();
        let writes = declared.relays.iter().map(|named| write(&context, named));
        let mut writes: Vec<Write> = writes.collect();
        if writes.len() > ROWS {
            // those that the page leaves out had it, as far as there are such
            writes.sort_by_key(Write::is_served);
        }
        // the name of a relay stands in its row, and once more over the lists
        let writes = First::of(writes.into_iter(), ROWS, |row| 2 * row.relay.as_str().len());
        let (delay, came) = match first_live {
            Some(FirstLive::After(delay)) => (Some(delay), None),
            other => (None, other),
        };
        EventPage {
            page: Page {
                title: format!("Event {} · kind {}", fmt::cut_id(id), kind.0),
                tables: view.tables,
                numbers: timeline.iter().map(|t| t.numbers.clone()).collect(),
                method: method(doc),
                sources: match doc.presence {
                    Some(_) => vec![of_relays, of_event],
                    None => vec![of_event],
                },
                alone: true,
                share: Some(Share {
                    path: path.clone(),
                    description: description(doc),
                }),
                as_of_ms: Some(as_of_ms),
                place: Some(Place::Events),
                instant: Some(format!("{path}?at={}", fmt::rfc3339(at))),
                cli: Some(format!("bigbrotr event {id}")),
                ..base
            },
            title: title(&context, doc),
            answer: with_relays(doc).map(|p| answer(p, delay)),
            person: known.person,
            kind,
            notice: notice(doc, view),
            unrecorded: known.unrecorded,
            line: doc
                .presence
                .as_ref()
                .map(|p| line(p, &path, known.reads))
                .unwrap_or_default(),
            meter: with_relays(doc)
                .map(|p| meter(p, known.reads))
                .unwrap_or_default(),
            more_writes: declared.more + writes.more,
            writes: writes.rows,
            came,
            requests: requests(doc, seen, known.is_all),
            tags: tags(event_tags),
            json,
            tag_names: tag_names(event_tags),
            timeline: timeline.map(|timeline| timeline.figure),
            sighted: sighted(&context, seen),
            gone_count: counted,
            gone,
            signed: signed.unwrap_or_default(),
            content,
            path,
            doc,
        }
    }

    fn has_relays(&self) -> bool {
        with_relays(self.doc).is_some()
    }

    fn at(&self) -> Html {
        let at = self.doc.presence.as_ref().map_or(0, |p| p.at_ms);
        fmt::instant(at, To::Second)
    }

    fn created(&self) -> Html {
        fmt::created_at(self.doc.event.created_at)
    }

    fn list_day(&self) -> String {
        let list = self.doc.write_relays.as_ref();
        list.map_or(String::new(), |list| created_day(list.list_created_at))
    }

    fn level(&self) -> &'static str {
        level(self.doc.level)
    }

    fn content_not_kept(&self, why: &str) -> Html {
        match why {
            "" => state::unknown(&format!("content not kept for kind {}", self.kind.0)),
            why => state::unknown(&format!("content not kept: {why}")),
        }
    }

    /// The bytes of the whole content.
    fn size(&self) -> Option<Html> {
        let content = self.doc.event.content.as_ref()?;
        Some(fmt::bytes(u64::try_from(content.len()).unwrap_or(u64::MAX)))
    }

    fn reference_value(&self) -> Html {
        state::value(None, "references", &self.doc.missing)
    }

    /// Why no number of the removals after a request to delete stands beside the other causes.
    fn requests_value(&self) -> Option<Html> {
        let by = &self.doc.presence.as_ref()?.counts.gone_by_cause;
        let path = "presence.gone_by_cause.deleted";
        let is_known = by.deleted.is_some();
        (!is_known).then(|| state::value(None, path, &self.doc.missing))
    }

    /// The declared relays that did not serve it, by what is said of each: the table of them has every one, so only a relay
    /// that is alone with its words is named here.
    fn off(&self) -> Vec<Off<'_>> {
        let mut off: Vec<Off<'_>> = Vec::new();
        for write in self.writes.iter().filter(|write| !write.is_served()) {
            let words = write.words();
            match off.iter_mut().find(|off| off.words == words) {
                Some(off) => off.relays.push(write),
                None => off.push(Off {
                    words,
                    relays: vec![write],
                }),
            }
        }
        off
    }

    /// How many more of them the page does not have.
    fn more_off(&self) -> u64 {
        let write = self.doc.write_relays.as_ref();
        let off = write.map_or(0, |write| write.declared - write.served);
        let here = self
            .writes
            .iter()
            .filter(|write| !write.is_served())
            .count();
        off.saturating_sub(u64::try_from(here).unwrap_or(u64::MAX))
    }

    fn not_asked(&self) -> u64 {
        let presence = self.doc.presence.as_ref();
        presence.map_or(0, |p| p.counts.unknown_by_reason.not_asked)
    }

    /// The causes of `presence.gone`, as `deleted 19`; `None`: no cause in the record.
    fn causes(&self) -> Vec<(Option<&'static str>, u64)> {
        let presence = self.doc.presence.as_ref();
        presence.map_or_else(Vec::new, |p| by_cause(&p.counts.gone_by_cause))
    }

    /// The counts of what cites the event, each with the filter that lists it.
    fn references(&self) -> Vec<(&'static str, u64, String)> {
        let Some(r) = self.doc.references else {
            return Vec::new();
        };
        let list = |kinds: &str| format!("/events?%23e={}&kinds={kinds}", self.doc.event.id);
        vec![
            ("cited by notes", r.cited_by_notes, list("1")),
            ("reactions", r.reactions, list("7")),
            ("reposts", r.reposts, list("6,16")),
            ("zaps", r.zaps, list("9735")),
        ]
    }

    /// The marks that the event has, and the ones that nothing says yet.
    fn marks(&self) -> Vec<Html> {
        let marks = self.doc.marks;
        let given = [
            (
                "deletion requested",
                "deletion_requested",
                marks.deletion_requested,
            ),
            (
                "vanish requested",
                "vanish_requested",
                marks.vanish_requested,
            ),
            ("expired", "expired", marks.expired),
            (
                "replaced",
                "replaced",
                state::word("marks", &self.doc.missing)
                    .is_none()
                    .then_some(marks.replaced),
            ),
        ];
        let shown = given
            .into_iter()
            .filter_map(|(name, field, mark)| match mark {
                Some(true) => Some(Html::text(name)),
                Some(false) => None,
                None => Some(not_known(name, field, &self.doc.missing)),
            });
        shown.collect()
    }

    /// Whether the record has the relays of the event.
    fn arrivals(&self) -> Html {
        match (&self.doc.presence, not_read(self.doc)) {
            (Some(_), _) => Html::text("of every relay"),
            (None, Some(word)) => state::unknown(word.label()),
            (None, None) => Html::text("no: which relays had it is not known"),
        }
    }

    fn is_gone_cut(&self) -> bool {
        u64::try_from(self.gone.rows.len()).is_ok_and(|shown| shown < self.gone_count)
    }

    fn is_valid(&self) -> bool {
        self.doc.level == Stored::Full
    }
}

/// How many of the relays that have a word on it had it, how many of them still do where some do not, and how long it
/// took to come here.
fn answer(presence: &EventPresence, delay: Option<Html>) -> Html {
    let c = &presence.counts;
    let served = (c.served, ["still serves it", "still serve it"]);
    let announced = (c.announced, ["still announces it", "still announce it"]);
    let still = [Some(served), Some(announced).filter(|(n, _)| *n > 0)];
    let still = still.into_iter().flatten().filter(|_| c.gone > 0);
    let still = still.map(|(n, [one, many])| {
        let words = if n == 1 { one } else { many };
        (fmt::number(n), words.to_owned())
    });
    let late = delay.map(|delay| (delay, "after its date, first seen live".to_owned()));
    let answer = Answer {
        // one that did not return it when asked again had it too
        value: fmt::number(c.served + c.announced + c.gone).into(),
        words: Html::text(&format!("of {} had it", fmt::counted(c.relays, "relay"))),
        also: still.chain(late).collect(),
        ..Answer::default()
    };
    answer.into()
}

/// What the words of the page mean.
fn method(doc: &EventDoc) -> Vec<Html> {
    let is_kept = doc.presence.is_some();
    let has_gone = doc.presence.as_ref().is_some_and(|p| p.counts.gone > 0);
    let lines = [
        (
            is_kept,
            "Served: the relay sent the event. Announced: it listed the id and never sent the event.",
        ),
        (
            is_kept,
            "What was seen stays true. A relay is called absent only when this installation asked it for the whole \
             time around the event and did not get it, or asked again later and did not get it.",
        ),
        (
            is_kept,
            "The relays are those that collect read, and each other one that an import says had the event.",
        ),
        (
            is_kept,
            "Unknown is not absent: the record cannot say whether these relays have the event.",
        ),
        (
            has_gone,
            "Not returned when asked again: an audit asked again over the time of the event, and the event was not \
             in the answer. The relay counts as absent from that moment. Whether it serves the event to another \
             reader is not known, and it can come back. Had it: the relays that gave or announced it once, with these. \
             Still: the others of them, which no audit since found without it.",
        ),
        (
            doc.write_relays.is_some(),
            "The write relays of the author are those of the version of the kind 10002 that held at the date of the \
             event, never the current one. Only the versions stored here count.",
        ),
        (
            !doc.marks.deletion_requested.is_none_or(|asked| !asked),
            "A request to delete is not an erasure: relays choose, and the event stays in the record with its mark.",
        ),
    ];
    let said = lines.into_iter().filter(|(is_here, _)| *is_here);
    said.map(|(_, line)| fmt::said(line)).collect()
}

/// `deletion requested: not measured here`.
fn not_known(name: &str, field: &str, missing: &Missing) -> Html {
    #[derive(Template)]
    #[template(source = "{{ name }}: {{ value }}", ext = "html")]
    struct NotKnown<'a> {
        name: &'a str,
        value: Html,
    }
    let value = state::value(None, &format!("marks.{field}"), missing);
    Html::of(&NotKnown { name, value })
}

/// A removal that no known request explains has no cause in the record, also where `deleted` is not known.
fn by_cause(by: &GoneByCause) -> Vec<(Option<&'static str>, u64)> {
    let causes = [
        (Some("retention"), by.retention),
        (Some("superseded"), by.superseded),
        (Some("deleted"), by.deleted.unwrap_or(0)),
        (Some("expired"), by.expired),
        (None, by.unexplained),
    ];
    causes.into_iter().filter(|(_, n)| *n > 0).collect()
}

/// The parts of the presence, which add up to the relays; a reason with no relay is left out.
fn line(presence: &EventPresence, path: &str, reads: bool) -> Vec<Counted> {
    let c = &presence.counts;
    let at = fmt::rfc3339(presence.at_ms);
    let list = |word: &str| Some(format!("{path}?presence={word}&at={at}"));
    let mut line = vec![
        Counted {
            lens: Lens::Ok,
            words: "served by",
            count: c.served,
            link: None,
        },
        Counted {
            lens: Lens::Open,
            words: "announced by",
            count: c.announced,
            link: None,
        },
    ];
    if reads || c.absent > 0 {
        line.push(Counted {
            lens: Lens::None,
            words: "absent at the last check on",
            count: c.absent,
            link: list("absent").filter(|_| c.absent > 0),
        });
    }
    let unknown = reasons(&c.unknown_by_reason).into_iter();
    line.extend(unknown.filter(|(_, n)| *n > 0).map(|(why, count)| Counted {
        lens: Lens::Unknown,
        words: reason(why),
        count,
        link: list("unknown"),
    }));
    line
}

fn meter(presence: &EventPresence, reads: bool) -> Html {
    let c = &presence.counts;
    let part = |share, name, count| Part { share, name, count };
    let absent = (reads || c.absent > 0).then(|| format!(", absent {}", fmt::count(c.absent)));
    let what = format!(
        "Of {}: served {}, announced {}{}, unknown {}",
        fmt::counted(c.relays, "relay"),
        fmt::count(c.served),
        fmt::count(c.announced),
        absent.unwrap_or_default(),
        fmt::count(c.unknown)
    );
    let parts = [
        part(Of::Yes, "served by", c.served),
        part(Of::Partly, "announced by", c.announced),
        part(Of::No, "absent at the last check on", c.absent),
        part(Of::Unknown, "unknown on", c.unknown),
    ];
    let parts = parts.into_iter().filter(|part| reads || part.count > 0);
    chart::meter_bar(&what, &parts.collect::<Vec<_>>())
}

/// The sentence for another site: counts, a kind and dates, no byte of the event.
fn description(doc: &EventDoc) -> String {
    match with_relays(doc) {
        Some(p) => {
            let gone = match p.counts.gone {
                0 => String::new(),
                n => format!(
                    " {} did not return it when asked again.",
                    fmt::counted(n, "relay")
                ),
            };
            format!(
                "Served by {} and announced by {} of {} at {}.{gone}",
                fmt::count(p.counts.served),
                fmt::count(p.counts.announced),
                fmt::counted(p.counts.relays, "relay"),
                fmt::day_of(p.at_ms)
            )
        }
        None => format!(
            "An event of kind {}, stored on {}. Which relays had it was not {}.",
            doc.event.kind,
            doc.insert_day,
            match (&doc.presence, not_read(doc)) {
                (Some(_), _) => "collected",
                (None, Some(_)) => "read this time",
                (None, None) => "recorded",
            }
        ),
    }
}

/// The title of every page of one event.
pub(super) fn title(context: &Context, doc: &EventDoc) -> Html {
    #[derive(Template)]
    #[template(
        source = r#"{% if let Some(path) = path %}<a href="{{ path }}">kind <span class="d">{{ kind }}</span></a>{% else %}kind <span class="d">{{ kind }}</span>{% endif %}{% if !name.is_empty() %} ({{ name }}){% endif %}"#,
        ext = "html"
    )]
    struct OfKind {
        path: Option<String>,
        kind: u16,
        name: &'static str,
    }
    #[derive(Template)]
    #[template(source = r#"level <span class="d">{{ level }}</span>"#, ext = "html")]
    struct Level {
        level: &'static str,
    }
    let kind = Kind(doc.event.kind);
    let mut facts = vec![
        Html::of(&OfKind {
            path: context.kind(kind.0),
            kind: kind.0,
            name: kind.name(),
        }),
        state::words(Lens::Ok, "id and signature verified at admission"),
        Html::of(&Level {
            level: level(doc.level),
        }),
    ];
    if kind.is_encrypted() {
        facts.push(Html::text("encrypted kind"));
    }
    if kind.is_restricted() {
        facts.push(Html::text("shown only with a token"));
    }
    if let Some(id) = event_id(&doc.event.id) {
        facts.push(fmt::short_note(&nip19::encode(&Input::Event(id))));
    }
    Title {
        kind: "Event".to_owned(),
        id: Some(fmt::whole_id(&doc.event.id)),
        facts,
        ..Title::default()
    }
    .into()
}

pub(super) fn level(level: Stored) -> &'static str {
    match level {
        Stored::Full => "full",
        Stored::Lean => "lean",
        Stored::Meta => "meta",
    }
}

/// What the reader must know first of a version of a coordinate.
fn notice(doc: &EventDoc, view: &View) -> Option<Html> {
    #[derive(Template)]
    #[template(
        source = r#"The coordinate <span class="id">{{ shown }}</span> has {% if is_replaced %}a newer version: <a href="/events/{{ path }}">the current version</a>. This page shows the version that was asked for by its id, as it was stored.{% else %}<a href="{{ versions }}"><span class="d">{{ count }}</span> stored {% if is_one %}version{% else %}versions{% endif %}</a>. The current one has the latest date of them; at the same date, the lowest id.{% endif %}"#,
        ext = "html"
    )]
    struct Versions {
        shown: String,
        path: String,
        versions: String,
        count: String,
        is_one: bool,
        is_replaced: bool,
    }
    let asked = matches!(view.address, Input::Address(_));
    let is_replaced = doc.marks.replaced;
    if !asked && !is_replaced {
        return None;
    }
    let coordinate = coordinate(doc)?;
    let d = coordinate.splitn(3, ':').nth(2).unwrap_or_default();
    let mut versions = format!(
        "/events?kinds={}&authors={}",
        doc.event.kind, doc.event.pubkey
    );
    if Kind(doc.event.kind).class() == Some(KindClass::Addressable) {
        versions.push_str(&format!("&%23d={}", escape(d)));
    }
    let shown = cut(&coordinate, 200).map_or_else(|| coordinate.clone(), |c| format!("{c}…"));
    let lead = if is_replaced {
        "Replaced by a newer version"
    } else {
        "This event is the current version of its coordinate"
    };
    let line = Html::of(&Versions {
        shown: fmt::visible(&shown),
        path: escape(&coordinate),
        versions,
        count: doc.versions.map_or(String::new(), |n| fmt::count(n.get())),
        is_one: doc.versions.is_some_and(|n| n.get() == 1),
        is_replaced,
    });
    Some(
        Notice {
            lead: lead.to_owned(),
            lines: vec![line],
            ..Notice::default()
        }
        .into(),
    )
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::Access;
    use bigbrotr_core::doc::{
        EventRelaysDoc, RetentionCause, RetentionProof, Transition, TransitionState,
    };

    use super::*;

    // Property: a relay that had the event and did not return it to an audit is named with its first sighting, the time
    // and the session of the audit and its cause, and since a request it counts as not returned. While the requests to
    // delete are not known, the word of it stands beside the causes. Source of truth: the golden documents of
    // docs/spec/api.md#res-event and #res-event-relays, whose relay `relay.snort.social` is it.
    #[test]
    fn a_relay_that_did_not_return_it() {
        let text = include_str!("../../../core/tests/golden/event-1.json");
        let doc: EventDoc = serde_json::from_str(text).unwrap();
        let relays = include_str!("../../../core/tests/golden/event_relays-1.json");
        let relays: EventRelaysDoc = serde_json::from_str(relays).unwrap();
        let person = Person::of(&doc.event.pubkey, None).unwrap();
        let declared = Declared::default();
        let known = || Beside {
            reads: true,
            seen: &relays.items,
            is_all: true,
            declared: &declared,
            person: &person,
            unrecorded: None,
            as_of_ms: 1,
        };
        let view = View {
            address: Input::Hex(event_id(&doc.event.id).unwrap()),
            is_whole: false,
            tables: Tables::Closed,
        };
        let page = Html::of(&EventPage::new(Page::default(), &doc, &view, known()));
        for words in [
            "did not return it when asked again (no cause in the record <span class=\"d\">1</span>)",
            r#"<span class="d">2026-11-28 14:03:11.902</span></td><td data-k="not returned (UTC)"><span class="d">2026-12-02 15:10</span>"#,
            r#"<span class="d">81630044</span></td><td data-k="change"><span class="d">gone</span>"#,
            "<code>unexplained</code>: no cause in the record",
        ] {
            assert!(page.as_str().contains(words), "{words}: {page}");
        }
        let mut lacks: serde_json::Value = serde_json::from_str(text).unwrap();
        lacks["presence"]["gone_by_cause"]["deleted"] = serde_json::Value::Null;
        lacks["missing"]["presence.gone_by_cause.deleted"] = "not_collected".into();
        let lacks: EventDoc = serde_json::from_value(lacks).unwrap();
        let page = Html::of(&EventPage::new(Page::default(), &lacks, &view, known()));
        let word = state::unknown("not collected");
        let words = format!("<span class=\"d\">1</span>&nbsp;· <code>deleted</code> {word})");
        assert!(page.as_str().contains(&words), "{page}");
        // The end of the audit: a request that came while it ran can be why the event is gone.
        let audited_ms = 1_796_224_289_000;
        assert_eq!(since(&relays.items, audited_ms), [1, 0, 0, 0]);
        assert_eq!(since(&relays.items, audited_ms + 1), [0, 0, 0, 1]);
    }

    // Property: each place of the pages that says how a relay gave the event says that it gave it only after a login:
    // the table, the numbers of the chart, the line of a declared relay and the list of the relays. Source of truth:
    // the golden sighting with its `access` changed here; docs/spec/api.md#res-event-relays.
    #[test]
    fn a_copy_from_behind_a_login_says_so() {
        let relays = include_str!("../../../core/tests/golden/event_relays-1.json");
        let relays: EventRelaysDoc = serde_json::from_str(relays).unwrap();
        let mut item = relays.items.into_iter().next().unwrap();
        item.presence = PresenceWord::Served;
        item.absent_as_of_ms = None;
        item.proof = None;
        for (access, says) in [
            (Access::Anon, "live"),
            (Access::Auth, "live, after a login"),
        ] {
            item.sightings[0].access = access;
            let doc = include_str!("../../../core/tests/golden/event-1.json");
            let doc: EventDoc = serde_json::from_str(doc).unwrap();
            // the chart begins with the second relay
            let mut other = item.clone();
            other.relay = "wss://other.example".to_owned();
            let known = Beside {
                reads: true,
                seen: &[item.clone(), other],
                is_all: true,
                declared: &Declared::default(),
                person: &Person::of(&doc.event.pubkey, None).unwrap(),
                unrecorded: None,
                as_of_ms: 1,
            };
            let view = View {
                address: Input::Hex(event_id(&doc.event.id).unwrap()),
                is_whole: false,
                tables: Tables::Closed,
            };
            let page = Html::of(&EventPage::new(Page::default(), &doc, &view, known));
            let table = format!(r#"<td class="w" data-k="method"><span class="say">{says}</span>"#);
            assert!(page.as_str().contains(&table), "{table}: {page}");
            let numbers = page.as_str().matches(&format!(">{says}<")).count();
            assert_eq!(numbers, 4, "the table and the numbers of the chart: {page}");
            let named = Named {
                relay: item.relay.clone(),
                item: Some(item.clone()),
                is_secret: false,
            };
            let proof = write(&Context::default(), &named).proof;
            assert!(proof.as_str().ends_with(&format!(", {says}")), "{proof}");
            let why = super::super::event_relays::why_of(&item);
            assert!(why.as_str().starts_with(says), "{why}");
        }
    }

    // Property: an event with no live sighting says where it came from, and history only when history asked for it. Source
    // of truth: `sightings.by_method` of the document written here.
    #[test]
    fn an_event_that_was_never_live() {
        let page = |req, neg, import| {
            let doc = include_str!("../../../core/tests/golden/event-1.json");
            let mut doc: EventDoc = serde_json::from_str(doc).unwrap();
            let seen = doc.sightings.as_mut().unwrap();
            seen.first_live_ms = None;
            (seen.by_method.live, seen.by_method.import) = (0, import);
            (seen.by_method.req, seen.by_method.neg) = (req, neg);
            let known = Beside {
                reads: true,
                seen: &[],
                is_all: true,
                declared: &Declared::default(),
                person: &Person::of(&doc.event.pubkey, None).unwrap(),
                unrecorded: None,
                as_of_ms: 1,
            };
            let view = View {
                address: Input::Hex(event_id(&doc.event.id).unwrap()),
                is_whole: false,
                tables: Tables::Closed,
            };
            Html::of(&EventPage::new(Page::default(), &doc, &view, known)).to_string()
        };
        let (history, import) = ("history found it", "it came with an import");
        for (page, says, not) in [
            (page(1, 0, 0), history, import),
            (page(0, 1, 2), history, import),
            (page(0, 0, 2), import, history),
        ] {
            assert!(page.contains(says) && !page.contains(not), "{says}: {page}");
        }
    }

    // Property: an event that more relays had than the page reads says the count of its document, not the count of the
    // rows, and gives no split since a request, which it cannot count. An event with a short content and long tags has
    // its signed form only when the reader asks for all of it. Source of truth: the document written here.
    #[test]
    fn a_page_counts_what_it_does_not_have() {
        let doc = include_str!("../../../core/tests/golden/event-1.json")
            .replace("\"gone\": 1,", "\"gone\": 600,")
            .replace("\"unexplained\": 1", "\"unexplained\": 600");
        let mut doc: EventDoc = serde_json::from_str(&doc).unwrap();
        doc.event.tags = Some(vec![vec!["p".to_owned(), "a".repeat(64)]; 1_000]);
        let relays = include_str!("../../../core/tests/golden/event_relays-1.json");
        let relays: EventRelaysDoc = serde_json::from_str(relays).unwrap();
        let page = |is_all, is_whole| {
            let known = Beside {
                reads: true,
                seen: &relays.items,
                is_all,
                declared: &Declared::default(),
                person: &Person::of(&doc.event.pubkey, None).unwrap(),
                unrecorded: None,
                as_of_ms: 1,
            };
            let view = View {
                address: Input::Hex(event_id(&doc.event.id).unwrap()),
                is_whole,
                tables: Tables::Closed,
            };
            Html::of(&EventPage::new(Page::default(), &doc, &view, known)).to_string()
        };
        let part = page(false, false);
        assert!(
            part.contains(r#"when asked again: <span class="d">600</span>&nbsp;relays</h3>"#),
            "{}",
            part.split("id=\"h-gone\"")
                .nth(1)
                .unwrap_or("no such block")
                .get(..200)
                .unwrap_or_default()
        );
        assert!(part.contains("all the absent relays") && part.contains("Show all of it"));
        assert!(!part.contains("<pre class=\"code signed\""));
        assert!(page(false, true).contains("<pre class=\"code signed\""));
        let request = |is_all| requests(&doc, &relays.items, is_all);
        assert!(request(false).iter().all(|r| r.since.is_none()));
        assert_eq!(request(true).is_empty(), request(false).is_empty());
    }

    // Property: a relay that had the event and has a horizon above it now is one of those that did not return it: it has a
    // row in their list, as the count of the document has it, and since a request of the author before that horizon it is
    // not unknown. Source of truth: docs/spec/data.md#presence, by hand.
    #[test]
    fn an_event_below_a_horizon_is_in_the_list() {
        let relays = include_str!("../../../core/tests/golden/event_relays-1.json");
        let mut relays: EventRelaysDoc = serde_json::from_str(relays).unwrap();
        let mut item = relays.items.remove(0);
        let Some(Proof::Transition(gone)) = item.proof else {
            panic!("the first relay has a gone row: {item:?}");
        };
        item.transitions.clear();
        item.proof = Some(Proof::Retention(RetentionProof {
            at_ms: gone.at_ms,
            ended_ms: gone.ended_ms,
            session: gone.session,
            access: Access::Anon,
            t_from: 0,
            t_min: u64::MAX,
            kind: None,
            cause: RetentionCause::Retention,
        }));
        let rows = super::gone(&Context::default(), std::slice::from_ref(&item));
        let of = |row: &Gone| (row.session, row.change, row.cause.to_string());
        let cause = "<code>retention</code>".to_owned();
        let shown: Vec<_> = rows.rows.iter().map(of).collect();
        assert_eq!(shown, [(gone.session, "horizon", cause)]);
        let since = |ms| super::since(std::slice::from_ref(&item), ms);
        assert!(gone.at_ms < gone.ended_ms);
        assert_eq!(since(gone.ended_ms), [1, 0, 0, 0]);
        assert_eq!(since(gone.ended_ms + 1), [0, 0, 0, 1]);

        // The relay has it again: a walk got the event, and a set of ids announced it. What came before a removal is over.
        let back = |method, at_ms| Transition {
            change: TransitionState::Back,
            at_ms,
            ended_ms: at_ms,
            session: 1,
            cause: None,
            method: Some(method),
        };
        let at_ms = gone.at_ms;
        let of = |transitions: Vec<Transition>, ms| {
            let mut item = item.clone();
            (item.presence, item.absent_as_of_ms) = (PresenceWord::Served, None);
            item.transitions = transitions;
            super::since(&[item], ms)
        };
        for (method, want) in [(Method::Req, [0, 1, 0, 0]), (Method::Neg, [0, 0, 1, 0])] {
            assert_eq!(of(vec![gone, back(method, at_ms + 1)], at_ms), want);
        }
        let lost_between = vec![
            back(Method::Req, at_ms - 1),
            gone,
            back(Method::Neg, at_ms + 1),
        ];
        assert_eq!(of(lost_between, at_ms - 1), [0, 0, 1, 0]);
        let later = vec![back(Method::Neg, at_ms), back(Method::Req, at_ms + 1)];
        assert_eq!(of(later, at_ms), [0, 1, 0, 0]);
    }

    // Property: the parts of a content are its whole text in its order, with each address apart, and a cut falls between
    // two characters. Source of truth: the text itself.
    #[test]
    fn a_content_keeps_its_text() {
        let text = "see https://a.example/x, http://b.example\nand httpx://c";
        let parts = links(text);
        let whole: String = parts.iter().map(|(part, _)| part.as_str()).collect();
        assert_eq!(whole, text);
        let links: Vec<&str> = parts
            .iter()
            .filter_map(|(part, is_link)| is_link.then_some(part.as_str()))
            .collect();
        assert_eq!(links, ["https://a.example/x,", "http://b.example"]);
        let parts = super::links("httphttp://a?u=https://b é");
        let words: Vec<&str> = parts.iter().map(|(part, _)| part.as_str()).collect();
        assert_eq!(words, ["http", "http://a?u=https://b", " é"]);
        assert_eq!(cut("aé", 2), Some("a"));
        assert_eq!(cut("aé", 3), None);
    }

    // Property: an event of the largest size that a relay accepts takes one pass: with 65,000 names of tags, or 58,000
    // addresses in its content, the parts are all there. A search from the start for each of them ran for many seconds
    // on a thread that every reader shares. Source of truth: the counts that the event is made of.
    #[test]
    fn the_largest_event_takes_one_pass() {
        let names: Vec<Vec<String>> = (0..65_000).map(|n| vec![format!("{n:x}")]).collect();
        let twice = [names.clone(), names].concat();
        let counted = tag_names(&twice);
        assert_eq!(counted.len(), 65_000);
        assert!(counted.iter().all(|(_, n)| *n == 2));
        assert_eq!(counted[64_999].0, format!("{:x}", 64_999));
        let parts = links(&"https:// ".repeat(58_000));
        assert_eq!(parts.iter().filter(|(_, is_link)| *is_link).count(), 58_000);
    }

    // Property: a tag of many values shows the first ones and how many more it has. Source of truth: the tag.
    #[test]
    fn a_tag_of_many_values_is_cut() {
        let of = |n: usize| tags(&[vec!["a".to_owned(); n + 1]]).rows.remove(0);
        assert_eq!((of(20).values.len(), of(20).more), (20, 0));
        assert_eq!((of(21).values.len(), of(21).more), (20, 1));
        assert_eq!(tags(&[Vec::new()]).rows.remove(0).more, 0);
    }

    // Property: the page of an event with the most and the longest tags, of characters that take the most bytes in the
    // HTML, is under 100 KB: with one that leaves no room to a second, and with some that have no room at all, which are
    // counted. Source of truth: docs/spec/web.md#speed.
    #[test]
    fn the_largest_tags_have_their_budget() {
        let doc = include_str!("../../../core/tests/golden/event-1.json");
        let mut doc: EventDoc = serde_json::from_str(doc).unwrap();
        for (characters, values, left) in [(90, 20, "999"), (256, 40, "1,000")] {
            doc.event.tags = Some(vec![vec!["\u{1}".repeat(characters); values]; 1_000]);
            let known = Beside {
                reads: true,
                seen: &[],
                is_all: true,
                declared: &Declared::default(),
                person: &Person::of(&doc.event.pubkey, None).unwrap(),
                unrecorded: None,
                as_of_ms: 1,
            };
            let view = View {
                address: Input::Hex(event_id(&doc.event.id).unwrap()),
                is_whole: false,
                tables: Tables::Closed,
            };
            let page = Html::of(&EventPage::new(Page::default(), &doc, &view, known));
            let page = page.as_str();
            let line = format!("{left}</span> more tags in the JSON.");
            assert!(page.contains(&line), "{line}: {page}");
            assert!(page.len() < 100_000, "{}", page.len());
        }
    }

    // Property: the page of an event is under 100 KB with the most relays that it reads, half of them with a proof that they
    // do not have it any more, with names of ordinary length and with long ones, and with a content of the characters
    // that take the most bytes in the HTML; what does not stand is counted, with a link to all of it. Source of truth:
    // docs/spec/web.md#speed.
    #[test]
    fn the_largest_event_has_its_budget() {
        let doc = include_str!("../../../core/tests/golden/event-1.json");
        let mut doc: Value = serde_json::from_str(doc).unwrap();
        doc["presence"]["gone"] = (RELAYS / 2).into();
        doc["presence"]["gone_by_cause"]["unexplained"] = (RELAYS / 2).into();
        let mut doc: EventDoc = serde_json::from_value(doc).unwrap();
        let seen = include_str!("../../../core/tests/golden/event_relays-1.json");
        let seen: EventRelaysDoc = serde_json::from_str(seen).unwrap();
        let had = |item: &&EventRelay| !item.sightings.is_empty();
        let one = seen.items.iter().find(had).unwrap();
        let long = "x".repeat(300);
        let worst = |n: usize| "\u{1}".repeat(n);
        // many tags that are long, and as many short ones as leave the signed event on the page
        let [many, some] = [
            vec![vec![worst(90); 20]; 1_000],
            vec![vec!["abcd".to_owned(); 20]; 20],
        ];
        let contents = [
            ("a text".to_owned(), &many),
            (worst(20_000), &many),
            ("http://a ".repeat(500), &many),
            (worst(800), &some),
        ];
        let mut sizes = Vec::new();
        for (name, (content, tags)) in ["", &long]
            .iter()
            .flat_map(|name| contents.iter().map(move |of| (name, of)))
        {
            let relays = (0..u32::from(RELAYS)).map(|n| {
                let mut item = one.clone();
                item.relay = format!("wss://relay-{n:03}.example.com/{name}");
                item.sightings.truncate(1);
                let first = item.sightings[0].first_seen_ms;
                item.sightings[0].method = Method::Live;
                item.sightings[0].delay_ms = Some(i64::from(n) * i64::from(n) * 997);
                item.first_seen_ms = Some(first);
                (item.presence, item.proof) = (PresenceWord::Served, None);
                if n % 2 == 1 {
                    item.presence = PresenceWord::Absent;
                    item.proof = Some(Proof::Transition(Transition {
                        at_ms: first + 1_000_000,
                        ended_ms: first + 1_090_000,
                        session: 41_207,
                        change: TransitionState::Gone,
                        cause: None,
                        method: None,
                    }));
                }
                item
            });
            let relays: Vec<EventRelay> = relays.collect();
            doc.event.content = Some(content.clone());
            doc.event.tags = Some((*tags).clone());
            let known = Beside {
                reads: true,
                seen: &relays,
                is_all: false,
                declared: &Declared {
                    relays: relays
                        .iter()
                        .map(|item| Named {
                            relay: item.relay.clone(),
                            item: Some(item.clone()),
                            is_secret: false,
                        })
                        .collect(),
                    more: 0,
                },
                person: &Person::of(&doc.event.pubkey, None).unwrap(),
                unrecorded: None,
                as_of_ms: 1,
            };
            let view = View {
                address: Input::Hex(event_id(&doc.event.id).unwrap()),
                is_whole: false,
                tables: Tables::Open,
            };
            let page = Html::of(&EventPage::new(Page::default(), &doc, &view, known));
            let page = page.as_str();
            let of = (name.len(), content.len());
            sizes.push((of, page.len(), page.contains(r#"<pre class="code signed""#)));
            assert!(
                page.contains("?presence=served,announced\">All the relays that still have it"),
                "{of:?}"
            );
            assert!(
                page.contains("?presence=absent\">all the absent relays"),
                "{of:?}"
            );
            // with long names fewer of them stand
            let more = if name.is_empty() { "490" } else { "" };
            let more = format!("{more}</span> more declared relays are not on this page");
            assert!(page.contains(&more), "{of:?}");
        }
        assert!(
            sizes.iter().all(|(_, bytes, _)| *bytes < 100_000),
            "{sizes:?}"
        );
        assert!(sizes.iter().any(|(.., is_signed)| *is_signed), "{sizes:?}");
    }

    // Property: with more sightings than the page reads, the numbers and the drawing give no exact count of the rest, with a
    // link to all of them; and with more write relays than it has rows, the one that did not serve the event is named,
    // and no other one is said to be without it. Source of truth: the relays here.
    #[test]
    fn a_cut_list_says_what_it_leaves_out() {
        let doc = include_str!("../../../core/tests/golden/event-1.json");
        let mut doc: Value = serde_json::from_str(doc).unwrap();
        doc["write_relays"]["declared"] = 12.into();
        doc["write_relays"]["served"] = 11.into();
        doc["write_relays"]["absent"] = 1.into();
        for word in ["announced", "unknown"] {
            doc["write_relays"][word] = 0.into();
        }
        let doc: EventDoc = serde_json::from_value(doc).unwrap();
        let seen = include_str!("../../../core/tests/golden/event_relays-1.json");
        let seen: EventRelaysDoc = serde_json::from_str(seen).unwrap();
        let had = |item: &&EventRelay| !item.sightings.is_empty();
        let one = seen.items.iter().find(had).unwrap();
        let relays = (0..u32::from(RELAYS)).map(|n| {
            let mut item = one.clone();
            item.relay = format!("wss://relay-{n:03}.example.com");
            item.sightings.truncate(1);
            item.sightings[0].method = Method::Live;
            item.sightings[0].delay_ms = Some(i64::from(n) * 997);
            (item.presence, item.proof) = (PresenceWord::Served, None);
            item
        });
        let relays: Vec<EventRelay> = relays.collect();
        let named = |item: &EventRelay| Named {
            relay: item.relay.clone(),
            item: Some(item.clone()),
            is_secret: false,
        };
        let mut declared: Vec<Named> = relays[..12].iter().map(named).collect();
        let last = declared[11].item.as_mut().unwrap();
        last.presence = PresenceWord::Absent;
        last.absent_as_of_ms = last.first_seen_ms;
        let page = |is_all| {
            let known = Beside {
                reads: true,
                seen: &relays,
                is_all,
                declared: &Declared {
                    relays: declared
                        .iter()
                        .map(|of| named(of.item.as_ref().unwrap()))
                        .collect(),
                    more: 0,
                },
                person: &Person::of(&doc.event.pubkey, None).unwrap(),
                unrecorded: None,
                as_of_ms: 1,
            };
            let view = View {
                address: Input::Hex(event_id(&doc.event.id).unwrap()),
                is_whole: false,
                tables: Tables::Open,
            };
            Html::of(&EventPage::new(Page::default(), &doc, &view, known)).to_string()
        };
        let part = page(false);
        assert!(
            part.contains(">At least <span class=\"d\">490</span> more sightings"),
            "{part}"
        );
        assert!(part.contains(">at least 490 more<"), "{part}");
        assert!(!part.contains("490 more sightings"), "{part}");
        let whole = page(true);
        assert!(
            whole.contains("><span class=\"d\">490</span> more sightings"),
            "{whole}"
        );
        assert!(whole.contains(">490 more sightings<"), "{whole}");
        let first = part.split("write relays <").nth(1).unwrap();
        let (first, _) = first.split_once("</p>").unwrap();
        let host = first.replace("<wbr>", "");
        assert!(host.contains("relay-011.example.com"), "{first}");
        assert!(!first.contains(" more"), "{first}");
        assert!(part.contains(">2</span> more declared relays are not on this page"));
    }
}
