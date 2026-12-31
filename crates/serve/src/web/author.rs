//! The page of an author (docs/spec/web.md#author): where the events of one key are, whether its declared relays hold
//! them, and what is kept of it. It answers in lines under the title, then gives the parts, each from one field of
//! `/v1/authors/{pubkey}`; a field that is not there yet has no part.

use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use bigbrotr_core::doc::{
    AuthorCounts, AuthorDoc, AuthorRankRun, CHECKED_EVENTS, DeclaredRelay, DeletionRequests,
    EventsDoc, FollowsChange, FoundOn, KindEvents, Marker, MissingWord, MonthEvents, OutboxReason,
    Profile, RelaysBucket, RelaysPerEvent, Stored,
};
use bigbrotr_core::nip19::{self, Input};
use bigbrotr_core::time::created_day;
use bigbrotr_core::{Kind, PubKey, clock};
use bigbrotr_query::{Filter, Newest, missing};
use serde_json::Value as Json;

use super::address::Address;
use super::blocks::{Answer, First, Source, Title, more_in, or_unread};
use super::chart::{
    self, Axis, Chart, Compared, Frame, Part, Plot, Rank, Ranking, Share as Of, Tables, Value,
    Whole,
};
use super::go_on::{self, Go};
use super::head::{Context, Share, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::person::Person;
use super::state;
use super::{about, events, fmt, relay};
use crate::http::api::authors::key;
use crate::http::params::{self, Params};
use crate::http::{App, Problem};

pub(super) const PATH: &str = "/authors/{pubkey}";
/// The most rows of the lists of the page, whose document has them all: a kind 10002 alone can name 25,000 relays.
const DECLARED: usize = 20;
const RELAYS: usize = 10;
const TARGETS: usize = 10;
const SEEDS: usize = 20;
const LATEST: u16 = 10;
/// The months of the chart, to the month of the data: an author can write any date.
const MONTHS: i64 = 120;
/// A chart with more months has one form, and its table the newest ones: the page has no bytes for more.
const TWO_FORMS: usize = 60;
const NEWEST: usize = 24;
/// The first number of relays of each column of the histogram: the document has a bucket for each number.
const FROM: [u32; 9] = [1, 2, 3, 6, 11, 21, 51, 101, 201];
/// The bytes that the page has of a target that this installation does not store: a tag can hold any text.
const TARGET: usize = 24;
/// The bytes of the text of a profile that the page has.
const ABOUT: usize = 2_000;

pub(super) async fn author(
    visit: Visit,
    State(app): State<Arc<App>>,
    Path(given): Path<String>,
    tables: Tables,
    mut p: Params,
) -> Result<Response, Problem> {
    p.one("tables", params::word::<String>);
    p.done()?;
    let key = params::part("pubkey", &given, key)?;
    let npub = nip19::encode(&Input::Author(key));
    if npub != given {
        // each author has one address
        return Ok(Redirect::permanent(&format!("/authors/{npub}")).into_response());
    }
    let (q, budget) = (visit.query(), visit.budget());
    let filter = Filter {
        authors: vec![PubKey(key.0)],
        limit: LATEST,
        ..Filter::default()
    };
    let doc = q.author(&key, budget);
    let (doc, latest) = visit
        .both(
            doc,
            q.events(&filter, Newest::ToNow(clock::now_ms()), None, budget),
        )
        .await;
    let doc = doc?;
    let latest = or_unread("Its latest events", latest)?.map_err(|unread| unread.notice);
    let person = Person::of(&doc.pubkey, doc.profile.as_ref()).ok_or_else(Problem::internal)?;
    let installation = &app.installation;
    let operator = Operator {
        name: installation.name().map(str::to_owned),
        contact: installation.about.contact.clone(),
    };
    let of_events = go_on::with("/events", "authors", &person.npub);
    let base = visit.page(format!("Author {}", person.short())).going_on(&[
        Go::Thing("/events", of_events, "All the events of this author"),
        Go::Place(Place::Ranking),
    ]);
    let page = AuthorPage::new(base, &doc, latest.as_ref(), person, operator, tables);
    Ok(Html::of(&page).into_response())
}

/// `[identity]`: who keeps what is kept.
#[derive(Clone, Debug, Default)]
struct Operator {
    name: Option<String>,
    contact: Option<String>,
}

/// One relay of the kind 10002.
struct Declared {
    relay: Html,
    marker: &'static str,
    since: Option<String>,
    counts: Option<(u64, u64)>,
    meter: Html,
    /// The events of the author that this relay had.
    events: Option<String>,
    reason: &'static str,
}

/// A kind of the author and what is kept of its events.
struct Kept {
    kind: u16,
    name: &'static str,
    events: u64,
    href: String,
    level: &'static str,
}

/// The chart of the months, and the events outside it.
struct Activity {
    chart: Chart,
    /// The months of the document before those that the table has.
    older: usize,
    outside: u64,
}

/// What a deletion request names, and the relays since the request.
#[derive(Clone)]
struct Asked {
    /// The request: its day and its page.
    at: String,
    request: String,
    /// The event that it names.
    event: Option<String>,
    kind: Option<u16>,
    /// `None`: the request is stored without its tags.
    target: Option<String>,
    /// Those that did not return it, that still served it, that still announced it, and of which that is not known.
    relays: Option<[u64; 4]>,
}

#[derive(Template)]
#[template(path = "author.html")]
struct AuthorPage<'a> {
    page: Page,
    title: Html,
    answer: Option<Html>,
    doc: &'a AuthorDoc,
    person: Person,
    declared: First<Declared>,
    found: First<(&'a FoundOn, Html, Option<String>)>,
    kinds: Vec<Kept>,
    /// The kinds as a ranked list, the most events first.
    ranked: Html,
    activity: Option<Activity>,
    /// The events of 90 days by the number of relays that held them.
    held: Option<Chart>,
    /// The targets of the deletion requests, the newest first.
    asked: First<Asked>,
    /// The seeds of the rank.
    seeds: First<&'a String>,
    /// The document of the page, where this serve answers it.
    json: Option<String>,
    /// What this page has nothing of, in sentences.
    absent: Vec<String>,
    /// `None`: no event of the key is dated up to now.
    latest: Option<Html>,
    all_events: String,
    about: Option<String>,
    operator: Operator,
}

impl<'a> AuthorPage<'a> {
    fn new(
        base: Page,
        doc: &'a AuthorDoc,
        latest: Result<&EventsDoc, &Html>,
        person: Person,
        operator: Operator,
        tables: Tables,
    ) -> AuthorPage<'a> {
        let context = base.context.clone();
        let json = context.json(format!("/v1/authors/{}", person.npub));
        let address = |more: &[(&str, &str)]| {
            let own = ("authors".to_owned(), person.npub.clone());
            Address(vec![own]).to("/events", &[], more)
        };
        // a list cannot be asked for by a relay whose path is hidden
        let seen_on = |relay: &str| relay::whole(relay).map(|_| address(&[("relay", relay)]));
        let list = doc.relay_list.as_deref().unwrap_or_default();
        // the document has them by URL: many relays to read from would leave no row to one that has an answer
        let mut list: Vec<&DeclaredRelay> = list.iter().collect();
        list.sort_by_key(|item| !is_write(item));
        let list = list
            .into_iter()
            .map(|item| declared(&context, item, seen_on(&item.relay), doc.checked_from));
        let found_on = doc.found_on.as_deref().unwrap_or_default();
        let found = found_on.iter().map(|found| {
            (
                found,
                relay::link(&context, &found.relay),
                seen_on(&found.relay),
            )
        });
        let kinds: Vec<Kept> = doc
            .kinds
            .iter()
            .flatten()
            .map(|kind| {
                let events = address(&[("kinds", &kind.kind.to_string())]);
                kept(kind, events)
            })
            .collect();
        let months = doc.months.as_deref();
        let activity = months.and_then(|months| activity(months, doc.as_of_ms));
        let held = doc.relays_per_event.as_ref();
        let held = held.and_then(|held| relays_per_event(&held.buckets));
        let seeds = doc.rank.as_ref().map(|rank| rank.run.seeds.as_slice());
        let seeds = seeds.unwrap_or_default();
        let asked: Vec<Asked> = doc.deletions.iter().flat_map(asked).collect();
        let of_months = activity.iter().flat_map(|activity| {
            let older = more_in(activity.older, false, &["month", "months"], json.as_deref());
            [activity.chart.numbers.clone(), older]
        });
        let numbers = of_months
            .chain(held.iter().map(|held| held.numbers.clone()))
            .collect();
        AuthorPage {
            page: Page {
                as_of_ms: Some(doc.as_of_ms),
                place: Some(Place::Events),
                tables,
                numbers,
                method: method(doc),
                sources: vec![Source {
                    json: json.clone(),
                    ..Source::new(&["bigbrotr.author/1"], doc.as_of_ms)
                }],
                share: Some(Share {
                    path: person.path(),
                    description: "What this installation saw of the events of one key.".to_owned(),
                }),
                ..base
            },
            title: Title {
                kind: "Author".to_owned(),
                id: Some(fmt::whole_id(&person.npub)),
                ..Title::default()
            }
            .into(),
            answer: answer(doc),
            declared: First::of(list, DECLARED, Declared::bytes),
            found: First::of(found, RELAYS, |(_, relay, events)| {
                relay.as_str().len() + events.as_ref().map_or(0, String::len)
            }),
            absent: absent(doc, activity.is_some()),
            ranked: ranked(&context, &kinds),
            kinds,
            activity,
            held,
            asked: First::of(asked.into_iter(), TARGETS, |_| 0),
            seeds: First::of(seeds.iter(), SEEDS, |_| 0),
            json,
            latest: match latest.map(|latest| latest.items.as_deref().unwrap_or_default()) {
                Ok([]) => None,
                Ok(items) => Some(events::latest(&context, items)),
                Err(unread) => Some(unread.clone()),
            },
            all_events: address(&[]),
            about: doc.profile.as_ref().and_then(about),
            operator,
            doc,
            person,
        }
    }

    /// The label for a relay list that this installation cannot have.
    fn no_list(&self) -> Option<&'static str> {
        state::word("relay_list", &self.doc.missing).map(MissingWord::label)
    }

    fn at(&self, seconds: &u64) -> Html {
        fmt::created_at(*seconds)
    }

    /// The share of the events of the relay whose authors declare it.
    fn declared_share(&self, found: &FoundOn) -> Html {
        let unknown = || self.unknown("not counted yet");
        found.declared_share.map_or_else(unknown, fmt::share)
    }

    /// The events of 90 days with the relays that held them, for the lines beside the chart.
    fn per_event(&self) -> Option<&RelaysPerEvent> {
        self.doc.relays_per_event.as_ref()
    }

    /// The day of the oldest event of the outbox check, when it leaves out older ones of the 90 days.
    fn checked_from(&self) -> Option<String> {
        self.doc.checked_from.map(created_day)
    }

    fn checked_events(&self) -> String {
        fmt::count(CHECKED_EVENTS.into())
    }

    /// Of them, those on no declared relay, and those with one.
    fn elsewhere(&self) -> Option<(u64, u64)> {
        self.per_event().and_then(on_no_declared)
    }

    /// The deletion requests that the document leaves out, when it does: "the newest 20 of 31 requests".
    fn newest_requests(&self) -> String {
        let of = self.doc.deletions.as_ref();
        let of = of.map(|of| (of.items.len(), of.requests));
        match of.filter(|(shown, all)| usize::try_from(*all).map_or(true, |all| all > *shown)) {
            Some((shown, all)) => format!("the newest {shown} of {} requests", fmt::count(all)),
            None => "the newest first".to_owned(),
        }
    }

    /// The targets that the requests name after the ten of each that the document has.
    fn not_looked_up(&self) -> u64 {
        let items = self.doc.deletions.iter().flat_map(|of| &of.items);
        items
            .map(|request| {
                let read = u64::try_from(request.targets.len()).unwrap_or(u64::MAX);
                request.named.unwrap_or(0).saturating_sub(read)
            })
            .sum()
    }

    /// Why a field of the document is null.
    fn missing(&self, path: &str) -> Html {
        state::value(None, path, &self.doc.missing)
    }

    fn unknown(&self, words: &str) -> Html {
        state::unknown(words)
    }

    /// `kinds 1, 30023`.
    fn list(&self, kinds: &[u16]) -> Html {
        self.page.context.kind_links(kinds)
    }

    /// Whether an encrypted kind of the author is stored whole.
    fn keeps_ciphertext(&self) -> bool {
        let mut kinds = self.kinds.iter();
        kinds.any(|k| Kind(k.kind).is_encrypted() && k.level == "full")
    }

    /// The kinds of the author under each level: whole, without content, less than that; then the encrypted ones.
    fn under(&self, level: &str, encrypted: bool) -> Vec<u16> {
        let kinds = self.kinds.iter();
        let kinds = kinds.filter(|k| Kind(k.kind).is_encrypted() == encrypted);
        kinds
            .filter(|k| encrypted || k.level == level)
            .map(|k| k.kind)
            .collect()
    }

    fn contact_href(&self) -> Option<&str> {
        about::contact_href(self.operator.contact.as_deref()?)
    }

    fn counted(&self, counts: &AuthorCounts, field: &str) -> Html {
        let value = match field {
            "followers" => counts.followers,
            "muted_by" => counts.muted_by,
            "reports_recd" => counts.reports_recd,
            "reports_sent" => counts.reports_sent,
            "notes" => counts.notes,
            "replies" => counts.replies,
            _ => counts.reactions_recd,
        };
        let path = format!("counts.{field}");
        state::value(value.map(fmt::number), &path, &self.doc.missing)
    }

    /// `counted` of the events of `kind` that the key signed, a link to their list.
    fn own(&self, counts: &AuthorCounts, field: &str, kind: &str) -> Html {
        #[derive(Template)]
        #[template(ext = "html", source = r#"<a href="{{ href }}">{{ count }}</a>"#)]
        struct Listed {
            href: String,
            count: Html,
        }
        let count = self.counted(counts, field);
        if state::word(&format!("counts.{field}"), &self.doc.missing).is_some() {
            return count;
        }
        let own = ("authors".to_owned(), self.person.npub.clone());
        let href = Address(vec![own]).to("/events", &[], &[("kinds", kind)]);
        Html::of(&Listed { href, count })
    }

    /// The list of the events of `kind` that name the key: each stored version of a list, those of now with those before.
    fn naming(&self, kind: &str) -> String {
        Address::default().to("/events", &[], &[("kinds", kind), ("#p", &self.doc.pubkey)])
    }

    /// Why there is no rank.
    fn no_rank(&self) -> Html {
        match self.doc.rank_state {
            Some(state) => state::unknown(state.sentence()),
            None => self.missing("rank"),
        }
    }

    /// `3.10e-6`.
    fn score(&self, score: &f64) -> String {
        format!("{score:.2e}")
    }

    fn hash(&self, run: &AuthorRankRun) -> Html {
        fmt::short_id(&run.seeds_hash)
    }

    fn follows(&self) -> Option<&FollowsChange> {
        self.doc.follows_change.as_ref()
    }
}

fn reason(why: Option<OutboxReason>) -> &'static str {
    match why {
        Some(OutboxReason::NotDeclaredForWrites) => "a read relay",
        Some(OutboxReason::NotCollected) => "not collected",
        Some(OutboxReason::NoEvents) => "no event of the 90 days that this relay has to hold",
        Some(OutboxReason::NotRecorded) => "not recorded",
        Some(OutboxReason::Removed) => "removed",
        Some(OutboxReason::NotCovered) => "not asked",
        Some(OutboxReason::BelowRetention) => "below retention",
        Some(OutboxReason::NotYet) => MissingWord::NotYet.label(),
        Some(OutboxReason::OverBudget) => MissingWord::OverBudget.label(),
        None => "",
    }
}

/// `seen` and `expected`, when they say something.
fn counts(item: &DeclaredRelay) -> Option<(u64, u64)> {
    let has_none = item.reason.is_some();
    item.seen.zip(item.expected).filter(|_| !has_none)
}

fn is_write(item: &DeclaredRelay) -> bool {
    item.marker != Marker::Read
}

/// A relay that this installation does not collect is a name: it can have no page here.
fn has_page(item: &DeclaredRelay) -> bool {
    item.reason != Some(OutboxReason::NotCollected)
}

impl Declared {
    /// What its name, its link and its meter need.
    fn bytes(&self) -> usize {
        let events = self.events.as_ref().map_or(0, String::len);
        self.relay.as_str().len() + events + self.meter.as_str().len()
    }
}

fn declared(
    context: &Context,
    item: &DeclaredRelay,
    events: Option<String>,
    checked_from: Option<u64>,
) -> Declared {
    let counts = counts(item);
    let meter = counts.map(|(seen, expected)| {
        let part = |share, name, count| Part { share, name, count };
        let what = format!("{}: seen {seen} of {expected} expected", item.relay);
        chart::meter_bar(
            &fmt::visible(&what),
            &[
                part(Of::Yes, "seen", seen),
                part(
                    Of::No,
                    "expected and not seen",
                    expected.saturating_sub(seen),
                ),
            ],
        )
    });
    Declared {
        relay: match has_page(item) {
            true => relay::link(context, &item.relay),
            false => relay::name(&item.relay),
        },
        marker: match item.marker {
            Marker::None => "none",
            Marker::Read => "read",
            Marker::Write => "write",
        },
        since: item.declared_since.map(created_day),
        counts,
        meter: meter.unwrap_or_default(),
        events,
        reason: match item.reason {
            Some(OutboxReason::NoEvents) if checked_from.is_some() => {
                "none of these events is one that this relay has to hold"
            }
            why => reason(why),
        },
    }
}

fn kept(kind: &KindEvents, href: String) -> Kept {
    Kept {
        kind: kind.kind,
        name: Kind(kind.kind).name(),
        events: kind.events,
        href,
        level: match kind.level {
            Some(Stored::Full) => "full",
            Some(Stored::Lean) => "lean",
            Some(Stored::Meta) => "meta",
            // the newest event was removed here
            None => "–",
        },
    }
}

/// The kinds with the most events: each name leads to the page of the kind, and each number to the events.
fn ranked(context: &Context, kinds: &[Kept]) -> Html {
    let names: Vec<(String, Option<String>)> = kinds
        .iter()
        .map(|kind| {
            let name = format!("kind {} {}", kind.kind, kind.name);
            (name.trim_end().to_owned(), context.kind(kind.kind))
        })
        .collect();
    let mut rows: Vec<Rank<'_>> = kinds
        .iter()
        .zip(&names)
        .map(|(kind, (name, page))| Rank {
            name,
            link: page.as_deref(),
            counted: Some(&kind.href),
            value: kind.events,
            before: None,
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.value));
    let frame = Frame {
        id: "by-kind",
        what: "Events by kind",
        is_narrow: false,
    };
    let ranking = Ranking {
        things: "Kind",
        unit: "Events",
        whole: Whole::Parts(["kind", "kinds"]),
        rows: 10,
        compared: Compared::Nothing,
    };
    chart::ranked(&frame, &ranking, &rows).figure
}

/// The parts of the page that have nothing to show, with the reason of each, in as few sentences as there are reasons.
fn absent(doc: &AuthorDoc, has_months: bool) -> Vec<String> {
    let parts = [
        ("the profile", "profile", doc.profile.is_some()),
        ("the kinds of its events", "kinds", doc.kinds.is_some()),
        (
            "the relays that had its events",
            "found_on",
            doc.found_on.is_some(),
        ),
        ("its events per month", "months", doc.months.is_some()),
        (
            "the relays of each of its events",
            "relays_per_event",
            doc.relays_per_event.is_some(),
        ),
        (
            "what followed its deletion requests",
            "deletions",
            doc.deletions.is_some(),
        ),
        (
            "its followers and other counts",
            "counts",
            doc.counts.is_some(),
        ),
        (
            "the followers that it gained and lost",
            "follows_change",
            doc.follows_change.is_some(),
        ),
    ];
    let missing = parts.iter().filter(|(.., is_there)| !is_there);
    let missing = missing
        .filter_map(|(name, path, _)| Some((state::word(path, &doc.missing)?, *name)))
        .collect::<Vec<_>>();
    let mut words: Vec<MissingWord> = Vec::new();
    for (word, _) in &missing {
        if !words.contains(word) {
            words.push(*word);
        }
    }
    let mut lines: Vec<String> = words
        .into_iter()
        .map(|word| {
            let names = missing.iter().filter(|(of, _)| *of == word);
            let names: Vec<&str> = names.map(|(_, name)| *name).collect();
            let label = word.label();
            let why = match word {
                MissingWord::NotYet => format!(" They are {}.", missing::FIRST_COUNT),
                _ => String::new(),
            };
            format!("Not here: {} ({label}).{why}", names.join(", "))
        })
        .collect();
    if doc.profile.is_none() && state::word("profile", &doc.missing).is_none() {
        lines.push("No profile of this key is stored here.".to_owned());
    }
    if doc.found_on.as_ref().is_some_and(Vec::is_empty) {
        lines.push("No relay was seen with an event of this key.".to_owned());
    }
    if doc.months.is_some() && !has_months {
        lines.push("No event of this key is dated up to now.".to_owned());
    }
    lines
}

/// The relays that the author declares for its own events.
fn writes(doc: &AuthorDoc) -> usize {
    let list = doc.relay_list.iter().flatten();
    list.filter(|item| is_write(item)).count()
}

/// The stored events of the key, the count of the last closed day, else of the months, which are read now; the days
/// that they span; and where they are. None for a key with no event.
fn answer(doc: &AuthorDoc) -> Option<Html> {
    let of_months = doc.months.as_ref();
    let of_months = of_months.map(|months| months.iter().map(|month| month.events).sum());
    let counted = doc.events.map(|events| events.total);
    let events = counted.or(of_months).filter(|events| *events > 0)?;
    let things = if events == 1 { "event" } else { "events" };
    let words = match doc.events {
        Some(of) => format!(
            "{things} seen, {} to {}",
            fmt::day_said(created_days(of.first_created_at)),
            fmt::day_said(created_days(of.last_created_at)),
        ),
        None => format!("{things} seen"),
    };
    let relays = |n: usize, words: [&str; 2]| {
        let [one, many] = words;
        (fmt::number(n), if n == 1 { one } else { many }.to_owned())
    };
    let had = doc.found_on.as_ref().filter(|found| !found.is_empty());
    let had = had.map(|found| {
        relays(
            found.len(),
            ["relay had one or more", "relays had one or more"],
        )
    });
    let declared = doc.relay_list.is_some() && !doc.one_time_key;
    let declared = declared.then(|| {
        relays(
            writes(doc),
            ["write relay declared", "write relays declared"],
        )
    });
    let held = doc.relays_per_event.as_ref();
    let held = held.filter(|held| held.events > held.not_recorded);
    let alone = held.map(|held| {
        let words = match held.on_one_relay {
            1 => "event of 90 days on one relay only",
            _ => "events of 90 days on one relay only",
        };
        (fmt::number(held.on_one_relay), words.to_owned())
    });
    let elsewhere = held.and_then(on_no_declared).map(|(none, _)| {
        let words = match none {
            1 => "event on no relay that it declared",
            _ => "events on no relay that it declared",
        };
        (fmt::number(none), words.to_owned())
    });
    let also = had.into_iter().chain(declared);
    let answer = Answer {
        value: fmt::number(events).into(),
        words: Html::text(&words),
        also: also.chain(alone).chain(elsewhere).collect(),
        ..Answer::default()
    };
    Some(answer.into())
}

/// The events that were seen on no declared relay, of those with one; none where no event has a declared relay.
fn on_no_declared(held: &RelaysPerEvent) -> Option<(u64, u64)> {
    let declared = held.declared.filter(|declared| *declared > 0)?;
    Some((held.on_no_declared?, declared))
}

/// The events by the number of their relays; none with no event on a relay.
fn relays_per_event(buckets: &[RelaysBucket]) -> Option<Chart> {
    let most = buckets.iter().map(|b| b.relays_max).max()?;
    let from: Vec<u32> = FROM.into_iter().take_while(|from| *from <= most).collect();
    let ends = from.iter().skip(1).map(|next| next - 1);
    let columns: Vec<(u32, u32)> = (from.iter().copied()).zip(ends.chain([u32::MAX])).collect();
    let names = columns.iter().map(|(from, to)| match *to {
        u32::MAX if *from == most => from.to_string(),
        u32::MAX => format!("{from} or more"),
        to if to == *from => from.to_string(),
        to => format!("{from} to {to}"),
    });
    let events = columns.iter().map(|(from, to)| {
        let own = (buckets.iter()).filter(|b| b.relays_min >= *from && b.relays_max <= *to);
        own.map(|b| b.events).sum()
    });
    let values: Vec<Value> = events.map(|n| Value::Whole(fmt::float(n))).collect();
    let frame = Frame {
        id: "held",
        what: "Events by the number of relays that held them",
        is_narrow: false,
    };
    let plot = Plot {
        x: Axis::Buckets {
            names: names.collect(),
            log: false,
            marks: Vec::new(),
        },
        period: "Relays",
        unit: "events",
    };
    Some(chart::columns(&frame, &plot, &values))
}

/// The targets of `requests`, those of the newest request first.
fn asked(requests: &DeletionRequests) -> impl Iterator<Item = Asked> + '_ {
    requests.items.iter().flat_map(|request| {
        let of = Asked {
            at: created_day(request.created_at),
            request: request.id.clone(),
            event: None,
            kind: None,
            target: None,
            relays: None,
        };
        let targets = request.targets.iter().map(|target| Asked {
            event: target.event.clone(),
            kind: target.kind,
            target: Some(fmt::first_bytes(&target.target, TARGET)),
            relays: (|| {
                let (gone, served) = (target.not_returned?, target.still_served?);
                Some([gone, served, target.still_announced?, target.not_known?])
            })(),
            ..of.clone()
        });
        let unread = request.named.is_none().then(|| of.clone());
        targets.chain(unread).collect::<Vec<_>>()
    })
}

/// Days since 1970-01-01, for a `created_at`.
fn created_days(seconds: u64) -> i64 {
    i64::try_from(seconds / 86_400).unwrap_or(i64::MAX)
}

/// What the numbers of the page count.
fn method(doc: &AuthorDoc) -> Vec<Html> {
    let list = doc.relay_list.as_ref().is_some_and(|list| !list.is_empty());
    let found = doc.found_on.as_ref().is_some_and(|found| !found.is_empty());
    let lines = [
        (
            true,
            "An event stands in the month that its author wrote in it (created_at), and an author can write any date.",
        ),
        (
            list,
            "An event is expected on a relay when the author named the relay at the time of the event, this \
             installation has read that time from the relay, and the relay still keeps events of that age. So the \
             number of expected events is not the same for each relay.",
        ),
        (
            list,
            "The relays are those of the current kind 10002. A relay with no marker is declared for reading and for \
             writing.",
        ),
        (
            found,
            "First day: the day on which this installation first got an event of this author from the relay.",
        ),
        (
            found,
            "By authors who declare it: the share of the events of the relay whose authors name the relay in their \
             own list. A low share says that other people’s clients send the events there, as to a relay that \
             collects from others, or to one that takes replies for its users.",
        ),
        (
            doc.relays_per_event.is_some(),
            "Relays per event: the events of the last 90 days, the newest 1,000 of them, by how many relays this \
             installation saw holding each. On no relay that it declared: the author named relays for its events at \
             that time, and the event was seen on none of them.",
        ),
        (
            doc.deletions
                .as_ref()
                .is_some_and(|asked| asked.requests > 0),
            "Deletion requests: a relay counts as one that did not return the event when this installation asked it for \
             the event after the request, or when it holds nothing as old as the event any more. A relay may never have \
             got the request, and one that does not return an event can have dropped it for another reason. Not known: \
             no copy came since, and no audit says that the event is gone.",
        ),
        (
            doc.profile.is_some(),
            "The profile is the current one of the versions stored here. A name and a text of a profile are what \
             its author wrote; nothing in them is checked.",
        ),
        (
            !doc.restricted_kinds.is_empty(),
            "Private messages and the data of applications are in no number of this page, stored or not: this \
             installation shows them only with a token.",
        ),
    ];
    let said = lines.into_iter().filter(|(is_here, _)| *is_here);
    said.map(|(_, line)| fmt::said(line)).collect()
}

/// The months since year 0, for a month `YYYY-MM`.
fn month_number(month: &str) -> Option<i64> {
    let (year, month) = month.split_once('-')?;
    let (year, month): (i64, i64) = (year.parse().ok()?, month.parse().ok()?);
    (1..=12).contains(&month).then(|| year * 12 + month - 1)
}

/// The months of the document up to the month of the data, a month with no event as 0.
fn activity(months: &[MonthEvents], as_of_ms: i64) -> Option<Activity> {
    let known: Vec<(i64, u64)> = months
        .iter()
        .filter_map(|m| Some((month_number(&m.month)?, m.events)))
        .collect();
    let now = month_number(fmt::day_of(as_of_ms).get(..7)?)?;
    let oldest = known
        .iter()
        .map(|(month, _)| *month)
        .filter(|month| *month <= now)
        .min();
    let first = oldest?.max(now - MONTHS + 1);
    let is_shown = |month: i64| (first..=now).contains(&month);
    let values = (first..=now).map(|month| {
        let events = known
            .iter()
            .find(|(m, _)| *m == month)
            .map_or(0, |(_, n)| *n);
        let events = fmt::float(events);
        if month == now {
            Value::so_far(events)
        } else {
            Value::Whole(events)
        }
    });
    let mut values: Vec<Value> = values.collect();
    let mut older = 0;
    let outside = known.iter().filter(|(month, _)| !is_shown(*month));
    let frame = Frame {
        id: "months",
        what: "Events per month",
        is_narrow: values.len() > TWO_FORMS,
    };
    let plot = |first: i64| Plot {
        x: Axis::Months {
            year: first.div_euclid(12),
            month: first.rem_euclid(12) + 1,
        },
        period: "Month",
        unit: "events",
    };
    let mut chart = chart::columns(&frame, &plot(first), &values);
    // the page has no bytes for a row of each month (docs/spec/web.md#speed)
    if values.len() > TWO_FORMS {
        let newest = values.split_off(values.len() - NEWEST);
        let from = first + i64::try_from(values.len()).unwrap_or(0);
        chart.numbers = chart::columns(&frame, &plot(from), &newest).numbers;
        older = known.iter().filter(|(month, _)| *month < from).count();
    }
    Some(Activity {
        chart,
        older,
        outside: outside.map(|(_, events)| events).sum(),
    })
}

/// The text `about` of a profile, up to `ABOUT` bytes of the page.
fn about(profile: &Profile) -> Option<String> {
    let said: Json = serde_json::from_str(profile.content.as_deref()?).ok()?;
    let text = said.get("about")?.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    Some(fmt::first_bytes(text, ABOUT))
}

#[cfg(test)]
mod tests {
    use bigbrotr_core::doc::{
        DeclaredRelay, KindEvents, Missing, MissingWord, MonthEvents, RankState, Verdict,
        VerdictState,
    };

    use super::super::page::Reader;
    use super::*;
    use crate::http::Mounted;

    const DOC: &str = include_str!("../../../core/tests/golden/author-1.json");
    const EVENTS: &str = include_str!("../../../core/tests/golden/events-1.json");

    fn golden() -> AuthorDoc {
        serde_json::from_str(DOC).unwrap()
    }

    /// The page of `doc`, or its part `id`.
    fn html(doc: &AuthorDoc, id: Option<&str>, operator: Operator) -> String {
        let latest = serde_json::from_str(EVENTS).unwrap();
        let person = Person::of(&doc.pubkey, doc.profile.as_ref()).unwrap();
        let (base, tables) = (Page::default(), Tables::Closed);
        let html = Html::of(&AuthorPage::new(
            base,
            doc,
            Ok(&latest),
            person,
            operator,
            tables,
        ))
        .to_string();
        let Some(id) = id else {
            return html;
        };
        let start = html.find("<section class=\"block").unwrap_or_default();
        let parts = html[start..].split("<section ");
        let part = parts
            .into_iter()
            .find(|part| part.contains(&format!("id=\"{id}\"")));
        part.unwrap_or_else(|| panic!("no part {id}")).to_owned()
    }

    /// Its text, with one space for each run of white space.
    fn text(doc: &AuthorDoc, id: Option<&str>, operator: Operator) -> String {
        let html = html(doc, id, operator);
        let html = html
            .split("</section>")
            .next()
            .filter(|_| id.is_some())
            .unwrap_or(&html);
        // a place where a long word can break is no space
        let html = html.replace("<wbr>", "");
        let text: Vec<&str> = html
            .split('<')
            .map(|part| part.split_once('>').map_or("", |(_, text)| text))
            .collect();
        let text = text.join(" ").replace("&nbsp;", " ").replace("&#38;", "&");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[track_caller]
    fn says(doc: &AuthorDoc, id: &str, all: &[&str]) {
        let text = text(doc, Some(id), Operator::default());
        for words in all {
            assert!(text.contains(words), "{id}: {words}: {text}");
        }
    }

    // Property: a list of more relays than the page has shows the first ones, and says how many more the list has.
    // Source of truth: the list written here.
    #[test]
    fn a_long_relay_list_is_cut() {
        let mut doc = golden();
        let one = doc.relay_list.as_ref().unwrap()[0].clone();
        doc.relay_list = Some(vec![one; 1_100]);
        let page = html(&doc, Some("declared"), Operator::default());
        assert_eq!(page.matches("<tr><td").count(), 20);
        says(&doc, "declared", &["1,080 more relays in the JSON."]);
        doc.relay_list.as_mut().unwrap().truncate(21);
        says(&doc, "declared", &["1 more relay in the JSON."]);
        doc.relay_list.as_mut().unwrap().truncate(20);
        assert!(!text(&doc, Some("declared"), Operator::default()).contains("more relay"));
        let one = doc.relay_list.as_ref().unwrap()[0].clone();
        doc.relay_list = Some(vec![one; 1_100]);
        let page = text(&doc, None, Operator::default());
        assert!(page.contains("1,100 write relays declared"), "{page}");
    }

    // Property: a relay that the author writes to has its row before those that it only reads from, whatever their URLs are:
    // it is the one that can have an answer. Source of truth: the list written here.
    #[test]
    fn a_write_relay_is_among_the_first() {
        let mut doc = golden();
        let list = doc.relay_list.take().unwrap();
        let read = |n: usize| {
            let relay = format!("wss://a{n:02}.example.org");
            DeclaredRelay {
                relay,
                ..list[1].clone()
            }
        };
        let reads = (0..30).map(read);
        doc.relay_list = Some(reads.chain([list[0].clone()]).collect());
        says(
            &doc,
            "declared",
            &["relay.damus.io none 2023-01-01 54 of 61"],
        );
    }

    // Property: a key whose every event is dated later than now has no newest event, and its page does not say that none
    // is stored: the line above counts them. Source of truth: the documents written here.
    #[test]
    fn events_of_a_later_date_are_stored() {
        let doc = golden();
        let mut latest: EventsDoc = serde_json::from_str(EVENTS).unwrap();
        latest.items = Some(Vec::new());
        let person = Person::of(&doc.pubkey, doc.profile.as_ref()).unwrap();
        let (base, tables) = (Page::default(), Tables::Closed);
        let operator = Operator::default();
        let page = AuthorPage::new(base, &doc, Ok(&latest), person, operator, tables);
        let page = Html::of(&page).to_string();
        assert!(
            page.contains("No event of this key is dated up to now"),
            "{page}"
        );
        assert!(!page.contains("No event of this key is stored"), "{page}");
    }

    // Property: the events of 90 days stand by the number of relays that held each, beside the two numbers that say which
    // of them few relays have; a count that has no relay in the record is named, never drawn as a 0; and with no number
    // the block is not there, and the page says why. Source of truth: the document of the core.
    #[test]
    fn relays_of_each_event() {
        let mut doc = golden();
        let all = text(&doc, None, Operator::default());
        for row in ["1 4 2 9 3 or more 48", "On one relay only: 4"] {
            assert!(all.contains(row), "{row}: {all}");
        }
        says(
            &doc,
            "held",
            &[
                "on no relay that the author declared: 1 of 61",
                "to 2026-12-09",
            ],
        );
        let held = doc.relays_per_event.as_mut().unwrap();
        (held.of_events, held.not_recorded, held.declared) = (3_000, 7, Some(0));
        says(
            &doc,
            "held",
            &[
                "The newest 61 of 3,000 events.",
                "The record names no relay of 7 of them.",
            ],
        );
        assert!(!text(&doc, Some("held"), Operator::default()).contains("declared"));
        let held = doc.relays_per_event.as_mut().unwrap();
        (held.events, held.of_events, held.not_recorded) = (1, 1, 0);
        says(&doc, "held", &["1 event."]);

        doc.relays_per_event = None;
        let word = ("relays_per_event".to_owned(), MissingWord::OverBudget);
        doc.missing.0.push(word);
        let all = text(&doc, None, Operator::default());
        assert!(!all.contains("Relays per event"), "{all}");
        assert!(
            all.contains("Not here: the relays of each of its events ("),
            "{all}"
        );
    }

    // Property: each target of a deletion request stands with its four numbers of relays; one that this installation
    // does not store has its text and no number, and a request without its tags says so; the page has 10 of them, and
    // says how many more the document has and how many the requests name after the ten of each that it has.
    // Source of truth: the document of the core.
    #[test]
    fn what_followed_a_deletion_request() {
        let mut doc = golden();
        says(
            &doc,
            "deletions",
            &[
                "the newest first",
                "2026-12-05 5e1f…1e0f kind 1 3 1 1 1",
                "2026-12-05 30023:74b5e5ee60b911b3e7… no published event of this author here",
                "2026-10-03 its tags are not stored",
            ],
        );
        let asked = doc.deletions.as_mut().unwrap();
        asked.requests = 31;
        let one = asked.items[0].targets[0].clone();
        asked.items[0].targets = vec![one; 40];
        says(
            &doc,
            "deletions",
            &[
                "the newest 2 of 31 requests",
                "31 more targets in the JSON.",
            ],
        );
        let page = html(&doc, Some("deletions"), Operator::default());
        assert_eq!(page.matches("<tr><td").count(), 10);

        let asked = &mut doc.deletions.as_mut().unwrap().items[0];
        asked.targets.truncate(10);
        asked.named = Some(25);
        says(
            &doc,
            "deletions",
            &["The requests name 15 more, after the first ten of each"],
        );

        doc.deletions.as_mut().unwrap().items.clear();
        assert!(!text(&doc, None, Operator::default()).contains("Deletion requests and"));
    }

    // Property: the text of a profile is never cut inside the escape of a character. Source of truth: the text.
    #[test]
    fn a_profile_is_cut_between_characters() {
        let mut profile = golden().profile.unwrap();
        let text = format!("{}{}", "a".repeat(1_995), "\u{202e}".repeat(9));
        profile.content = Some(serde_json::json!({ "about": text }).to_string());
        let said = about(&profile).unwrap();
        assert_eq!(said, format!("{}…", "a".repeat(1_995)));
    }

    /// The relay `n` with a host name of 253 characters, the longest that there is.
    fn longest(n: usize) -> String {
        let label = "r".repeat(63);
        format!("wss://{label}.{label}.{label}.{}{n:04}", "r".repeat(57))
    }

    // Property: with the most rows that each block can have, relays of the longest names, texts of the characters that take
    // the most bytes in the HTML, and every link, the page is under 100 KB for a visitor and for the operator. Source of
    // truth: docs/spec/web.md#speed.
    #[test]
    fn the_largest_page_has_its_budget() {
        let hostile = |characters| "\u{1}".repeat(characters);
        let mut doc = golden();
        let one = doc.relay_list.as_ref().unwrap()[0].clone();
        let named = |n| {
            // the longest path: it alone takes more than the room of the list
            let relay = match n {
                1 => format!("wss://a.example/{}", "&".repeat(2_032)),
                n => longest(n),
            };
            DeclaredRelay {
                relay,
                ..one.clone()
            }
        };
        doc.relay_list = Some((0..1_100).map(named).collect());
        let one = doc.found_on.as_ref().unwrap()[0].clone();
        let named = |n| FoundOn {
            relay: longest(n),
            ..one.clone()
        };
        doc.found_on = Some((0..1_100).map(named).collect());
        let held = doc.relays_per_event.as_mut().unwrap();
        held.buckets = (1..=300)
            .map(|n| RelaysBucket {
                relays_min: n,
                relays_max: n,
                events: 1_000_000,
            })
            .collect();
        let asked = &mut doc.deletions.as_mut().unwrap().items[0];
        let one = asked.targets[0].clone();
        let mut none = one.clone();
        (none.event, none.kind, none.target) = (None, None, hostile(100));
        asked.targets = [one, none].into_iter().cycle().take(40).collect();
        asked.named = Some(2_000);
        let one = doc.kinds.as_ref().unwrap()[0];
        let levels = [Stored::Full, Stored::Lean, Stored::Meta];
        let of = |kind: u16| KindEvents {
            kind,
            level: Some(levels[usize::from(kind % 3)]),
            ..one
        };
        doc.kinds = Some((0..=u16::MAX).map(of).collect());
        let month = |n: u64| MonthEvents {
            month: format!("{}-{:02}", 2007 + n / 12, n % 12 + 1),
            events: 1_000_000 + n,
        };
        doc.months = Some((0..240).map(month).collect());
        let said = serde_json::json!({
            "name": hostile(5_000), "nip05": hostile(5_000), "about": hostile(5_000),
        });
        doc.profile.as_mut().unwrap().content = Some(said.to_string());
        let run = &mut doc.rank.as_mut().unwrap().run;
        run.seeds = vec![run.seeds[0].clone(); 1_000];
        let mut latest: EventsDoc = serde_json::from_str(EVENTS).unwrap();
        let one = latest.items.as_ref().unwrap()[0].clone();
        let named = |kind| {
            let mut one = one.clone();
            (one.event.kind, one.event.content) = (kind, Some(hostile(400)));
            (one.marks.replaced, one.marks.expired) = (true, Some(true));
            one
        };
        latest.items = Some((30_000..30_010).map(named).collect());
        let operator = Reader::Token {
            public: true,
            ops: true,
        };
        for reader in [Reader::Visitor, operator] {
            let base = Page {
                context: Context {
                    reader,
                    name: Some("Example Observatory".to_owned()),
                    origin: Some("https://observatory.example.org".to_owned()),
                    config: Some("0".repeat(64)),
                    verdict: Some(Verdict {
                        state: VerdictState::Fail,
                        reason: Some("RoleDown".to_owned()),
                        value: Some("census".to_owned()),
                        fix: vec!["docker compose up -d".to_owned()],
                    }),
                    mounted: Mounted::of(&["/relays/{relay}", "/kinds/{kind}", "/docs"]),
                },
                ..Page::default()
            };
            let person = Person::of(&doc.pubkey, doc.profile.as_ref()).unwrap();
            let operator = Operator {
                name: Some("Example Observatory".to_owned()),
                contact: Some("ops@example.org".to_owned()),
            };
            let page = AuthorPage::new(base, &doc, Ok(&latest), person, operator, Tables::Closed);
            let page = Html::of(&page).to_string();
            assert!(page.contains(r#"<a href="/v1/authors/"#), "{page}");
            assert!(!page.contains("&#38;&#38;"), "{page}");
            assert!(page.len() < 100_000, "{reader:?}: {}", page.len());
        }
    }

    // Property (`web::author_rank_counts`): the block prints the counts, then the rank, the position and the score with
    // the line of the run and the sentence, in that order, and the follows gained and lost with theirs. Source of
    // truth: the document of the core, its values written by hand, and docs/spec/web.md#author.
    #[test]
    fn the_counts_stand_before_the_rank() {
        let doc = golden();
        let text = text(&doc, Some("rank"), Operator::default());
        let mut rest = text.as_str();
        for words in [
            "Followers 1,873",
            "Muted by 12",
            "Reports received 3 0 sent",
            "Notes 1,203",
            "replies 101",
            "reactions received 4,210",
            "2023-01-01 00:00:01",
            "counted to 2026-12-09",
            "Rank 25 of 100",
            "Position 20,518 of 6,728,225 nodes",
            "Score 3.10e-6",
            "Run 412 · counted to 2026-12-09 · seeds: 10 keys",
            "6,728,225 nodes · 6,420,574 with a stored list · 527,115 with no out-edge · 50,676,898 edges",
            "80 passes · converged",
            "An opinion from the point of view of these seeds.",
        ] {
            let at = rest.find(words);
            rest = &rest[at.unwrap_or_else(|| panic!("{words}: {rest}"))..];
        }
        says(
            &doc,
            "follows",
            &[
                "Followers gained 41",
                "Followers lost 9",
                "Only the follow lists this installation stored",
            ],
        );
    }

    // Property (`web::author_rank_states`, `web::no_verdict_words`): each reason for no rank has its words, every count
    // stays, a count that is not known says so and is no 0, and no word of the two parts is a verdict on the key.
    // Source of truth: docs/spec/web.md#author.
    #[test]
    fn the_counts_stay_without_a_rank() {
        let mut doc = golden();
        doc.rank = None;
        for (state, words) in [
            (
                RankState::NoSeeds,
                "no ranking: set [rank] seeds, for example your own key",
            ),
            (RankState::NoConvergedRun, "no converged run yet"),
            (
                RankState::OverTheMemoryBound,
                "the follow graph is over the memory bound",
            ),
            (
                RankState::ComputedAnew,
                "computed anew, back some minutes after the statistics are complete",
            ),
            (RankState::NotInTheGraph, "not in the follow graph"),
        ] {
            doc.rank_state = Some(state);
            says(
                &doc,
                "rank",
                &[words, "Followers 1,873", "Muted by 12", "replies 101"],
            );
        }
        let counts = doc.counts.as_mut().unwrap();
        counts.muted_by = None;
        doc.missing = Missing(vec![(
            "counts.muted_by".to_owned(),
            MissingWord::NotMeasured,
        )]);
        says(&doc, "rank", &["Muted by not measured"]);
        let page = text(&doc, None, Operator::default()).to_lowercase();
        for word in ["global", "trust", "reputation", "spam score"] {
            assert!(!page.contains(word), "{word}");
        }
        // before v0.10 the document has neither
        doc.counts = None;
        doc.follows_change = None;
        let page = text(&doc, None, Operator::default());
        assert!(!page.contains("Rank and counts") && !page.contains("Followers gained"));
    }

    // Property (`web::author_outbox`): the page says first how many events were seen, when, on how many relays, and how
    // many write relays the author declares; the block of each declared relay has its counts or its reason, and a
    // one-time key and a key with no list have their sentence. Source of truth: the document of the core and
    // docs/spec/web.md#author.
    #[test]
    fn the_answer_stands_first() {
        let mut doc = golden();
        let page = text(&doc, None, Operator::default());
        let line = "1,840 events seen, 1 January 2023 to 8 December 2026 2 relays had one or more \
                    2 write relays declared 4 events of 90 days on one relay only \
                    1 event on no relay that it declared Events per month";
        let (answer, blocks) = (page.find(line), page.find("Declared relays"));
        assert!(answer.is_some() && answer < blocks, "{page}");
        says(
            &doc,
            "declared",
            &[
                "wss:// relay.damus.io none 2023-01-01 54 of 61",
                "inbox.example.org read – a read relay",
                "paid.example.net write 2026-06-01 not asked",
                "last 90 days",
                "Seen of expected, 90 d",
            ],
        );
        // more events than the check takes: it says of which, and no number of the block is of the 90 days
        doc.checked_from = Some(1_796_083_200);
        let of_these = [
            "its newest 1,000 events since 2026-12-01 · to 2026-12-09",
            "54 of 61",
        ];
        says(&doc, "declared", &of_these);
        let page = text(&doc, None, Operator::default());
        assert!(!page.contains("Seen of expected, 90 d"), "{page}");
        doc.checked_from = None;
        says(
            &doc,
            "kinds",
            &[
                "1 kind 1 short text note 1,203 65.4 %",
                "2 kind 7 reaction 590 32.1 %",
            ],
        );
        // a secret path that the document hides is in no link
        let mut hidden = golden();
        hidden.found_on.as_mut().unwrap()[0].relay = "wss://relay.damus.io/…".to_owned();
        says(&hidden, "found", &["wss:// relay.damus.io/… 1,771 yes"]);
        let found = html(&hidden, Some("found"), Operator::default());
        assert!(
            !found.contains("%E2%80%A6") && !found.contains("relay=wss://relay.damus.io"),
            "{found}"
        );

        doc.relay_list = None;
        let page = text(&doc, None, Operator::default());
        assert!(!page.contains("Declared relays"), "{page}");
        assert!(
            page.contains("No relay list of this key is stored here"),
            "{page}"
        );
        doc.one_time_key = true;
        let page = text(&doc, None, Operator::default());
        assert!(page.contains(
            "Every event of this key is of a kind that a fresh key signs each time: it is in no author statistic"
        ));
    }

    // Property (`web::author_blocks_equal_document`): each relay is in the one list, whoever declares it, with the share of
    // its events whose authors declare it; one that is not counted says so. Source of truth: the document.
    #[test]
    fn every_relay_is_in_one_list() {
        let mut doc = golden();
        let found = &mut doc.found_on.as_mut().unwrap()[1];
        (found.events, found.declared_share) = (1_700, Some(0.02));
        let page = text(&doc, Some("found"), Operator::default());
        assert!(page.contains("relay.example.net 1,700 no 2.0 %"), "{page}");
        doc.found_on.as_mut().unwrap()[1].declared_share = None;
        let page = text(&doc, Some("found"), Operator::default());
        assert!(
            page.contains("relay.example.net 1,700 no not counted yet"),
            "{page}"
        );
    }

    // Property (`web::author_what_is_kept`): each kind stands under its level, the encrypted ones apart, and the line of
    // the operator is there only with a name or a contact. Source of truth: the document of the core and `[identity]`.
    #[test]
    fn what_is_kept_names_each_kind() {
        let mut doc = golden();
        let level = |kind, level| KindEvents {
            kind,
            events: 2,
            level: Some(level),
        };
        doc.kinds
            .as_mut()
            .unwrap()
            .extend([level(4, Stored::Lean), level(6, Stored::Lean)]);
        says(
            &doc,
            "kept",
            &[
                "Kept in full: kinds 1 , 3 , 0 , 10002 .",
                "Kept without content: kind 6 (level lean ).",
                "Kept as id, kind and time: kind 7 (level meta ).",
                "Encrypted kinds: kind 4 . The ciphertext is not kept.",
                "A deletion request is stored and marks its targets.",
            ],
        );
        let nobody = text(&doc, Some("kept"), Operator::default());
        assert!(
            !nobody.contains("The operator of this installation"),
            "{nobody}"
        );
        let operator = Operator {
            name: Some("Example Observatory".to_owned()),
            contact: Some("mailto:ops@example.org".to_owned()),
        };
        let kept = text(&doc, Some("kept"), operator);
        let wanted =
            "The operator of this installation: Example Observatory, mailto:ops@example.org";
        assert!(kept.contains(wanted), "{kept}");
    }

    // Property: the months run without a hole to the month of the data, at most 120 of them; of more than 60 the table has
    // the newest 24 and the number of the older ones that the document has; the events that an author dated before or
    // after them are counted apart. Source of truth: by hand (2026-12-09 is the time of the data).
    #[test]
    fn the_months_end_now() {
        let at = |month: &str, events| MonthEvents {
            month: month.to_owned(),
            events,
        };
        let of = |months: &[MonthEvents]| {
            let found = activity(months, 1_796_812_937_104)?;
            let numbers = found.chart.numbers.to_string();
            let rows: Vec<&str> = numbers.split("<tr><td>").skip(1).collect();
            let month = |row: &&str| row.split('<').next().unwrap().to_owned();
            let rows = (month(rows.first()?), month(rows.last()?), rows.len());
            Some((rows, found.older, found.outside))
        };
        let name = |from: &str, rows, older, outside| {
            Some((
                (from.to_owned(), "2026-12".to_owned(), rows),
                older,
                outside,
            ))
        };
        assert_eq!(
            of(&[at("2026-10", 1), at("2026-12", 2)]),
            name("2026-10", 3, 0, 0)
        );
        let odd = [at("1970-01", 3), at("2026-11", 1), at("2099-05", 4)];
        assert_eq!(of(&odd), name("2025-01", 24, 1, 7));
        let edge = [at("2016-12", 5), at("2017-01", 1), at("2024-12", 1)];
        assert_eq!(of(&edge), name("2025-01", 24, 3, 5));
        assert_eq!(of(&[at("2022-01", 1)]), name("2022-01", 60, 0, 0));
        assert_eq!(of(&[at("2021-12", 1)]), name("2025-01", 24, 1, 0));
        assert_eq!(of(&[at("2099-05", 4)]), None);
        assert_eq!(of(&[]), None);
    }
}
