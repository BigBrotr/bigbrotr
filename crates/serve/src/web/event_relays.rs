//! The relays of one event with some presence words, each with its proof or its reason (docs/spec/web.md#event):
//! `/events/{id}?presence=absent`.

use askama::Template;
use bigbrotr_core::doc::{EventRelay, EventRelaysDoc, PresenceWord, Proof, UnknownReason};
use bigbrotr_core::nip19::Input;
use bigbrotr_core::url::escape;
use bigbrotr_query::EventRelayFilter;

use super::blocks::Source;
use super::event::{cause, reason, reasons, same_instant, title, word};
use super::fmt::{self, To};
use super::go_on::Go;
use super::head::{Context, Visit};
use super::html::Html;
use super::page::{Page, Place};
use super::relay;
use super::state;
use crate::http::Problem;
use crate::http::params;

/// The page of the relays of the event of `input` with one of `words`.
pub(super) async fn page(
    visit: &Visit,
    input: &Input,
    at_ms: Option<i64>,
    words: Vec<PresenceWord>,
    asked: &params::Page,
) -> Result<Html, Problem> {
    let names: Vec<&str> = words.iter().map(|w| w.as_str()).collect();
    let names = names.join(",");
    let filter = EventRelayFilter::Words(words.clone());
    let at = at_ms.and_then(same_instant);
    let (q, limit, after) = (visit.query(), asked.limit, asked.after());
    q.check_relays(input, at, &filter, limit, after)?;
    let found = q.event_found(input, at_ms, visit.budget()).await?;
    let list = q.event_relays(&found, at, &filter, limit, after).await?;
    let doc = found.doc();
    // `at` binds each cursor, so the next page has it only when the reader gave it
    let query = |limit: u16| {
        let at = at_ms.map_or(String::new(), |ms| format!("&at={}", fmt::rfc3339(ms)));
        format!("?presence={names}{at}&limit={limit}")
    };
    let context = visit.context();
    let json = context.json(format!("/v1/events/{}/relays", doc.event.id));
    let of_page = json
        .as_ref()
        .map(|json| format!("{json}{}", query(asked.limit)));
    let rows = list.items.iter().map(|item| row(context, item)).collect();
    let next = list.next.as_ref();
    let path = format!("/events/{}", doc.event.id);
    let next = next.map(|next| {
        let cursor = escape(next);
        format!("{path}{}&cursor={cursor}", query(asked.limit))
    });
    Ok(Html::of(&RelaysPage {
        page: Page {
            as_of_ms: Some(list.as_of_ms),
            place: Some(Place::Events),
            sources: vec![Source {
                json: of_page,
                sql: Some(format!(
                    "SELECT * FROM bb.presence_of(id = '{}', at = '{}') ORDER BY relay",
                    doc.event.id,
                    fmt::moment(list.at_ms, To::Milli)
                )),
                ..Source::new(&["bb.presence_of"], list.as_of_ms)
            }],
            ..visit
                .page(format!("Relays of event {}", fmt::cut_id(&doc.event.id)))
                .going_on(&[Go::Place(Place::Coverage)])
        },
        title: title(context, doc),
        event: &doc.event.id,
        created_at: doc.event.created_at,
        heads: heads(&words, &list),
        reasons: match words.contains(&PresenceWord::Unknown) {
            true => list.presence.as_ref().map(|p| {
                let by = reasons(&p.unknown_by_reason).into_iter();
                by.filter(|(_, n)| *n > 0)
                    .map(|(why, n)| (reason(why), n))
                    .collect()
            }),
            false => None,
        }
        .unwrap_or_default(),
        sizes: [50, 100, 500]
            .map(|n| (n, format!("{path}{}", query(n))))
            .to_vec(),
        next,
        rows,
        list: &list,
    }))
}

/// Each word of the page with its relays: `absent 1,204`.
fn heads(words: &[PresenceWord], list: &EventRelaysDoc) -> Vec<(Html, u64)> {
    let Some(p) = &list.presence else {
        return Vec::new();
    };
    let count = |w: &PresenceWord| match w {
        PresenceWord::Served => p.served,
        PresenceWord::Announced => p.announced,
        PresenceWord::Absent => p.absent,
        PresenceWord::Unknown => p.unknown,
    };
    words.iter().map(|w| (word(*w), count(w))).collect()
}

struct Row {
    relay: Html,
    word: Html,
    /// The date of an absence, the first sighting of a relay that had it.
    at: Html,
    why: Html,
}

fn row(context: &Context, item: &EventRelay) -> Row {
    let at = item.absent_as_of_ms.or(item.first_seen_ms);
    Row {
        relay: relay::link(context, &item.relay),
        word: word(item.presence),
        at: at.map_or_else(
            || Html::text("–"),
            |ms| Html::text(&fmt::moment(ms, To::Minute)),
        ),
        why: why_of(item),
    }
}

/// `Why` of `item`.
pub(super) fn why_of(item: &EventRelay) -> Html {
    Html::of(&Why {
        item,
        reason: item.reason.map(why),
    })
}

/// What proves the word of a relay, or why there is none.
#[derive(Template)]
#[template(path = "event-relay-why.html")]
struct Why<'a> {
    item: &'a EventRelay,
    reason: Option<(&'static str, &'static str)>,
}

impl Why<'_> {
    fn second(&self, s: &u64) -> Html {
        fmt::created_at(*s)
    }

    fn milli(&self, ms: &i64) -> Html {
        fmt::instant(*ms, To::Milli)
    }

    /// What an `absent` stands on.
    fn absence(&self) -> Option<&Proof> {
        let of = self.item;
        of.proof
            .as_ref()
            .filter(|_| of.presence == PresenceWord::Absent)
    }

    /// Of the last time that the event vanished.
    fn cause(&self) -> Html {
        cause(self.item.transitions.last().and_then(|last| last.cause))
    }
}

/// An unknown word and what it means (docs/spec/api.md#presence).
fn why(why: UnknownReason) -> (&'static str, &'static str) {
    let means = match why {
        UnknownReason::NotAsked => "no reading of history got to the time of the event yet",
        UnknownReason::Refused => "the relay refused each reading that asked for that time",
        UnknownReason::NotProvable => {
            "a reading asked for that time, but its answer cannot prove an absence"
        }
        UnknownReason::RestrictedKind => "relays serve this kind only to the keys it names",
        UnknownReason::Removed => "the copies of that time were removed here by prune or keep",
    };
    (reason(why), means)
}

#[derive(Template)]
#[template(path = "event-relays.html")]
struct RelaysPage<'a> {
    page: Page,
    title: Html,
    event: &'a str,
    created_at: u64,
    list: &'a EventRelaysDoc,
    heads: Vec<(Html, u64)>,
    reasons: Vec<(&'static str, u64)>,
    rows: Vec<Row>,
    sizes: Vec<(u16, String)>,
    next: Option<String>,
}

impl RelaysPage<'_> {
    fn created(&self) -> Html {
        fmt::created_at(self.created_at)
    }

    fn at(&self) -> Html {
        fmt::instant(self.list.at_ms, To::Second)
    }

    fn unknown(&self, words: &str) -> Html {
        state::unknown(words)
    }
}
