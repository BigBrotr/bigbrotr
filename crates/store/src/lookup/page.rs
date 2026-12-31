//! `bigbrotr.event_relays/1` (docs/spec/api.md#res-event-relays) and the presence summary of an event: the words of
//! `bb.presence_of` (every relay that collect read up to the instant or that has a sighting) joined with the sightings of
//! the event, each with the alias URL that it came by.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use bigbrotr_core::doc::{
    Cost, EventRelay, EventRelaysDoc, EventRelaysFormat, GoneByCause, Link, Links, Missing,
    MissingWord, NamesRelays, Presence, PresenceCounts, PresenceWord, Proof, Provenance,
    RelaySighting, RemovalCause, Transition, TransitionState, UnknownByReason, UnknownReason,
};
use bigbrotr_core::time::{End, Time};
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{Access, Method};
use serde::Deserialize;

use super::cursor::{self, Place, RelayPlace};
use super::{Head, LookupError, Reads, event, lists};
use crate::migrations::view;
use crate::{Error, ch_error};

/// The relays that a page lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventRelayFilter {
    /// The relays with one of these words.
    Words(Vec<PresenceWord>),
    /// The relay of this URL (any address of it), whatever its word: one item.
    Relay(RelayUrl),
}

impl EventRelayFilter {
    /// The words of a page that asks for none: the relays that gave the event or its id.
    pub const DEFAULT: [PresenceWord; 2] = [PresenceWord::Served, PresenceWord::Announced];
}

impl Default for EventRelayFilter {
    fn default() -> EventRelayFilter {
        EventRelayFilter::Words(EventRelayFilter::DEFAULT.to_vec())
    }
}

/// The sort key of an item: its first sighting, `None` when it has none, and the place of its URL.
pub(super) type Key = (Option<i64>, RelayPlace);

/// The relays with a sighting come first.
fn order(a: &Key, b: &Key) -> Ordering {
    (a.0.is_none(), a.0, &a.1).cmp(&(b.0.is_none(), b.0, &b.1))
}

/// The place of the page of the event `id` (hex) and of `filter` that `cursor` asks for at `now_ms`. Its cursors bind the
/// event, the filter, and the instant `at` when the caller gives one: a walk with none follows `as_of`.
pub(super) fn place(
    id: &str,
    filter: &EventRelayFilter,
    at: Option<Time>,
    cursor: Option<&str>,
    now_ms: i64,
) -> Result<Place<Key, 1>, LookupError> {
    let (name, asked) = match filter {
        EventRelayFilter::Words(words) => ("presence", each_once(words).into()),
        // One item has no next page, so no page gives a cursor of this filter.
        EventRelayFilter::Relay(url) => ("relay", url.as_str().into()),
    };
    let fields = cursor::Fields::from([("id", id.into()), (name, asked)]);
    Place::of(fields, [("at_ms", at)], cursor, now_ms)
}

/// The path of the relays of the event `id` that `filter` names, at the instant `at`.
pub(super) fn link(id: &str, filter: &EventRelayFilter, at: Option<Time>) -> Link {
    let mut link = Link::to(format!("{}/relays", event::path(id)));
    if let Some(at) = at {
        link = link.with("at", &at.written(End::First));
    }
    match filter {
        EventRelayFilter::Relay(url) => link.with("relay", url.as_str()),
        words if *words == EventRelayFilter::default() => link,
        EventRelayFilter::Words(words) => link.with("presence", &each_once(words).join(",")),
    }
}

/// `words` in their one order.
fn each_once(words: &[PresenceWord]) -> Vec<&'static str> {
    let words: BTreeSet<PresenceWord> = words.iter().copied().collect();
    words.into_iter().map(PresenceWord::as_str).collect()
}

/// One sighting: the first time that the event appeared on a canonical relay by one method, access and import run (`None`:
/// this installation).
#[derive(clickhouse::Row, Deserialize)]
pub(super) struct Row {
    relay: String,
    pub(super) method: String,
    access: String,
    pub(super) import_id: Option<u16>,
    pub(super) first_seen_ms: i64,
    delay_ms: Option<i64>,
    /// The address by which it came.
    address: String,
}

/// The word of one relay with what it stands on: `reason` with `unknown` alone, `absent_as_of_ms` with `absent`.
#[derive(Clone, Debug)]
pub(super) struct Answer {
    pub(super) relay: String,
    pub(super) word: PresenceWord,
    reason: Option<UnknownReason>,
    absent_as_of_ms: Option<i64>,
    proof: Option<Proof>,
    /// With `absent` where the event vanished: its cause.
    gone: Option<RemovalCause>,
    /// Every change up to the instant, by `at_ms`.
    transitions: Vec<Transition>,
}

#[derive(clickhouse::Row, Deserialize)]
struct WordRow {
    relay: String,
    presence: String,
    reason: Option<String>,
    absent_as_of: Option<i64>,
    cause: Option<String>,
    proof: String,
    moves: Vec<(String, i64, String)>,
}

/// `at_ms` as the `at` of the presence rule: ClickHouse reads a bare number or a text by its digits, and refuses those of
/// the first days of 1970. An instant before 1970 is 1970.
fn instant(at_ms: i64) -> String {
    format!("fromUnixTimestamp64Milli(toInt64({}))", at_ms.max(0))
}

fn bad(view: &'static str, detail: String) -> LookupError {
    LookupError::Row { view, detail }
}

impl WordRow {
    fn answer(self) -> Result<Answer, LookupError> {
        let bad = |detail: String| bad("bb.presence_of", detail);
        let mut reason = None;
        let word = match (self.presence.as_str(), self.reason.as_deref()) {
            ("served", None) => PresenceWord::Served,
            ("announced", None) => PresenceWord::Announced,
            ("absent", None) if self.absent_as_of.is_some() => PresenceWord::Absent,
            ("unknown", Some(why)) => {
                reason = Some(match why {
                    "not_asked" => UnknownReason::NotAsked,
                    "refused" => UnknownReason::Refused,
                    "not_provable" => UnknownReason::NotProvable,
                    "restricted_kind" => UnknownReason::RestrictedKind,
                    "removed" => UnknownReason::Removed,
                    other => return Err(bad(format!("reason {other}"))),
                });
                PresenceWord::Unknown
            }
            (word, reason) => {
                let as_of = self.absent_as_of;
                return Err(bad(format!(
                    "word {word} reason {reason:?} as of {as_of:?}"
                )));
            }
        };
        let cause = |cause: String| {
            serde_json::from_value(cause.into()).map_err(|e| bad(format!("cause: {e}")))
        };
        let proof = match self.proof.as_str() {
            "{}" => None,
            proof => {
                let read = serde_json::from_str::<Proof>(proof);
                Some(read.map_err(|e| bad(format!("proof {proof}: {e}")))?)
            }
        };
        // the last text is the cause of a `vanished` and the method of an `appeared`
        let moved = |(change, at_ms, how): (String, i64, String)| {
            let (change, cause, method) = match change.as_str() {
                "vanished" => (TransitionState::Vanished, Some(cause(how)?), None),
                "appeared" => (TransitionState::Appeared, None, Some(method(&how)?)),
                other => return Err(bad(format!("change {other}"))),
            };
            Ok(Transition {
                change,
                at_ms,
                cause,
                method,
            })
        };
        Ok(Answer {
            relay: self.relay,
            word,
            reason,
            absent_as_of_ms: self.absent_as_of,
            proof,
            gone: self.cause.map(cause).transpose()?,
            transitions: self
                .moves
                .into_iter()
                .map(moved)
                .collect::<Result<_, _>>()?,
        })
    }
}

/// The sightings of the event `id`, the first seen first. An address of a relay has changes of its own: the relay has the
/// first of them.
pub(super) async fn seen(reads: &Reads<'_>, id: &str) -> Result<Vec<Row>, Error> {
    reads
        .query(&format!(
            "SELECT relay, method, access, import_id, toUnixTimestamp64Milli(min(noticed_at)) AS first_seen_ms, \
                    argMin(tuple(delay_ms), (noticed_at, url != relay, url)).1 AS delay_ms, \
                    argMin(url, (noticed_at, url != relay, url)) AS address \
             FROM {} WHERE change = 'appeared' GROUP BY relay, method, access, import_id \
             ORDER BY first_seen_ms, relay, method, access, import_id",
            view("bb.presence_changes_of", &[("id", &format!("'{id}'"))])
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the sightings of the event"))
}

/// The words of the stored event `id` at `at_ms` on every relay that collect read up to then or that has a sighting of it: the rule of
/// `bb.presence_of`. The rule names the facts of the event some 40 times, and the engine reads a scalar query again for
/// each name, so they come first and go in as a value.
pub(super) async fn answers(
    reads: &Reads<'_>,
    (id, kind, pubkey, created_at): (&str, u16, &str, u64),
    at_ms: i64,
) -> Result<Vec<Answer>, LookupError> {
    let facts: Option<String> = reads
        .query(&format!(
            "SELECT toString(facts) FROM bigbrotr.stored_facts WHERE kind = {kind} AND pubkey = unhex('{pubkey}') \
             AND created_at = {created_at} AND id = unhex('{id}')"
        ))
        .fetch_optional()
        .await
        .map_err(ch_error("read the facts of the event"))?;
    // no row: a prune took the event after its body was read
    let facts = facts.ok_or(LookupError::NotFound)?;
    let id = format!("'{id}'");
    let rule = view(
        "event_presence",
        &[
            ("relay", "''"),
            ("id", &id),
            ("at", &instant(at_ms)),
            ("event", &facts),
        ],
    );
    let rows: Vec<WordRow> = reads
        .query(&format!(
            "SELECT relay, presence, reason, toUnixTimestamp64Milli(absent_as_of) AS absent_as_of, cause, proof, moves \
             FROM {rule} ORDER BY relay"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the presence of the event"))?;
    rows.into_iter().map(WordRow::answer).collect()
}

/// The presence summary of `answers`: the four words over the collected relays, `unknown` by reason and `gone` by
/// cause.
pub(super) fn summary(answers: &[Answer]) -> Result<Presence, LookupError> {
    let of = |word| crate::count(answers.iter().filter(|a| a.word == word).count());
    let by = |reason| crate::count(answers.iter().filter(|a| a.reason == Some(reason)).count());
    let gone = |cause| crate::count(answers.iter().filter(|a| a.gone == Some(cause)).count());
    Presence::try_from(PresenceCounts {
        relays: crate::count(answers.len()),
        served: of(PresenceWord::Served),
        announced: of(PresenceWord::Announced),
        absent: of(PresenceWord::Absent),
        gone: crate::count(answers.iter().filter(|a| a.gone.is_some()).count()),
        unknown: of(PresenceWord::Unknown),
        gone_by_cause: GoneByCause {
            superseded: gone(RemovalCause::Superseded),
            deleted: Some(gone(RemovalCause::Deleted)),
            expired: gone(RemovalCause::Expired),
            unexplained: gone(RemovalCause::Unexplained),
        },
        unknown_by_reason: UnknownByReason {
            not_asked: by(UnknownReason::NotAsked),
            refused: by(UnknownReason::Refused),
            not_provable: by(UnknownReason::NotProvable),
            restricted_kind: by(UnknownReason::RestrictedKind),
            removed: by(UnknownReason::Removed),
        },
    })
    .map_err(|e| bad("bb.presence_of", e.to_string()))
}

fn method(text: &str) -> Result<Method, LookupError> {
    match text {
        "live" => Ok(Method::Live),
        "req" => Ok(Method::Req),
        "neg" => Ok(Method::Neg),
        "import" => Ok(Method::Import),
        other => Err(bad("bb.presence_changes_of", format!("method {other}"))),
    }
}

fn access(text: &str) -> Result<Access, LookupError> {
    match text {
        "anon" => Ok(Access::Anon),
        "auth" => Ok(Access::Auth),
        other => Err(bad("bb.presence_changes_of", format!("access {other}"))),
    }
}

/// The page of the relays of the event of `head` at `at_ms` that `filter` names: at most `limit` items, at least 1 (a page
/// of none would give a `next` that a walk follows for ever), after the key of `place`.
pub(super) async fn relays(
    reads: &Reads<'_>,
    head: &Head,
    at_ms: i64,
    filter: &EventRelayFilter,
    place: &Place<Key, 1>,
    limit: usize,
) -> Result<EventRelaysDoc, LookupError> {
    let (event, provenance) = (&head.doc.event, head.doc.provenance);
    let mut doc = EventRelaysDoc {
        format: EventRelaysFormat::V1,
        at_ms,
        provenance,
        presence: None,
        items: Vec::new(),
        missing: Missing::default(),
        next: None,
        plan: super::Plan::IdIndex.as_str().to_owned(),
        cost: Cost::default(),
        as_of_ms: reads.as_of().await?,
        links: Links::default(),
    };
    let of = (&*event.id, event.kind, &*event.pubkey, event.created_at);
    let answers = answers(reads, of, at_ms).await?;
    let one = match filter {
        EventRelayFilter::Words(_) => None,
        EventRelayFilter::Relay(url) => Some(collected(reads, url, &answers).await?),
    };
    if provenance == Provenance::Off {
        let missing = ["presence", "items"].map(|f| (f.to_owned(), MissingWord::NotRecorded));
        doc.missing = Missing(missing.into());
        return Ok(doc);
    }
    doc.presence = Some(summary(&answers)?);
    let rows = seen(reads, &event.id).await?;
    if rows.is_empty() {
        reads.unseen(head).await?;
    }
    let sightings = Sightings::new(&rows, at_ms);
    let mut page = sorted(reads, &sightings, &answers).await?;
    page.retain(|(_, a)| match filter {
        EventRelayFilter::Words(words) => words.contains(&a.word),
        EventRelayFilter::Relay(_) => one.as_ref() == Some(&a.relay),
    });
    if let Some(after) = &place.after {
        page.retain(|(k, _)| order(k, after).is_gt());
    }
    let limit = limit.max(1);
    let has_more = page.len() > limit;
    page.truncate(limit);
    if let (true, Some((last, _))) = (has_more, page.last()) {
        doc.next = Some(place.next(last.clone()));
    }
    let page: Vec<&Answer> = page.into_iter().map(|(_, a)| a).collect();
    doc.items = items(&sightings, &page)?;
    Ok(doc)
}

/// The first relays of an event with one of some words: those with a sighting before the others, as a page of its relays
/// with these words lists them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FirstRelays {
    pub items: Vec<EventRelay>,
    /// Whether more relays follow.
    pub has_more: bool,
    /// The write relays that the author declared for the time of the event, by their URLs, each with its item: `None`
    /// for one that collect did not read up to the instant, and for one that the reader does not see.
    pub declared: Vec<(RelayUrl, Option<EventRelay>)>,
}

impl NamesRelays for FirstRelays {
    fn hide_paths(&mut self) {
        let declared = self
            .declared
            .iter_mut()
            .filter_map(|(_, item)| item.as_mut());
        for item in self.items.iter_mut().chain(declared) {
            item.hide_paths();
        }
    }
}

/// The first `limit` relays with one of `words` and the `declared` ones, from the rows of the two views.
pub(super) async fn first(
    reads: &Reads<'_>,
    (rows, answers): (&[Row], &[Answer]),
    at_ms: i64,
    (words, limit): (&[PresenceWord], usize),
    declared: Vec<(RelayUrl, String)>,
) -> Result<FirstRelays, LookupError> {
    let sightings = Sightings::new(rows, at_ms);
    let sorted = sorted(reads, &sightings, answers).await?;
    let names: HashSet<&str> = declared.iter().map(|(_, relay)| &**relay).collect();
    let answers = sorted.iter().map(|(_, a)| *a);
    let (listed, unlisted): (Vec<&Answer>, Vec<&Answer>) =
        answers.partition(|a| words.contains(&a.word));
    let (first, others) = listed.split_at(limit.min(listed.len()));
    let others = others.iter().chain(&unlisted);
    let others = others.filter(|a| names.contains(&*a.relay));
    let page: Vec<&Answer> = first.iter().chain(others).copied().collect();
    let mut items = items(&sightings, &page)?;
    let item = |url: &RelayUrl, relay: &str| {
        let item = items.iter().find(|item| item.relay == relay);
        item.filter(|_| reads.door.finds(url).is_ok()).cloned()
    };
    let declared = declared
        .iter()
        .map(|(url, relay)| (url.clone(), item(url, relay)));
    let declared = declared.collect();
    items.truncate(first.len());
    Ok(FirstRelays {
        items,
        has_more: first.len() < listed.len(),
        declared,
    })
}

/// The sightings of an event up to one instant by relay, the first seen first.
struct Sightings<'r>(HashMap<&'r str, Vec<&'r Row>>);

impl<'r> Sightings<'r> {
    fn new(rows: &'r [Row], at_ms: i64) -> Sightings<'r> {
        let mut of: HashMap<&str, Vec<&Row>> = HashMap::new();
        for row in rows.iter().filter(|r| r.first_seen_ms <= at_ms) {
            of.entry(&row.relay).or_default().push(row);
        }
        Sightings(of)
    }

    fn of(&self, relay: &str) -> &[&'r Row] {
        self.0.get(relay).map_or(&[], Vec::as_slice)
    }

    fn first_ms(&self, relay: &str) -> Option<i64> {
        self.of(relay).first().map(|r| r.first_seen_ms)
    }
}

/// `answers` in the order of the pages, each with its key.
async fn sorted<'a>(
    reads: &Reads<'_>,
    sightings: &Sightings<'_>,
    answers: &'a [Answer],
) -> Result<Vec<(Key, &'a Answer)>, LookupError> {
    let numbers = numbers(reads, answers).await?;
    let key = |a: &Answer| {
        let number = numbers.get(&a.relay).copied().unwrap_or_default();
        (
            sightings.first_ms(&a.relay),
            RelayPlace::of(&a.relay, number),
        )
    };
    let mut sorted: Vec<(Key, &Answer)> = answers.iter().map(|a| (key(a), a)).collect();
    sorted.sort_by(|a, b| order(&a.0, &b.0));
    Ok(sorted)
}

/// The item of each relay of `page`.
fn items(sightings: &Sightings<'_>, page: &[&Answer]) -> Result<Vec<EventRelay>, LookupError> {
    let sighting = |r: &&Row| -> Result<RelaySighting, LookupError> {
        Ok(RelaySighting {
            method: method(&r.method)?,
            access: access(&r.access)?,
            import_id: r.import_id,
            first_seen_ms: r.first_seen_ms,
            delay_ms: r.delay_ms,
            alias: (r.address != r.relay).then(|| r.address.clone()),
        })
    };
    let item = |a: &&Answer| {
        let sightings = sightings.of(&a.relay);
        Ok(EventRelay {
            relay: a.relay.clone(),
            presence: a.word,
            reason: a.reason,
            absent_as_of_ms: a.absent_as_of_ms,
            first_seen_ms: sightings.first().map(|r| r.first_seen_ms),
            sightings: sightings.iter().map(sighting).collect::<Result<_, _>>()?,
            transitions: a.transitions.clone(),
            proof: a.proof.clone(),
        })
    };
    page.iter().map(item).collect()
}

/// The registry numbers of the relays of `answers` with a secret path: the others stand by their URLs alone.
async fn numbers(
    reads: &Reads<'_>,
    answers: &[Answer],
) -> Result<HashMap<String, u32>, LookupError> {
    let is_secret = |url: &&str| canonical(url).is_ok_and(|relay| relay.secret_path());
    let secret: BTreeSet<&str> = answers.iter().map(|a| a.relay.as_str()).collect();
    let secret: BTreeSet<&str> = secret.into_iter().filter(is_secret).collect();
    let mut numbers = HashMap::new();
    for list in lists(secret) {
        let rows: Vec<(String, u32)> = reads
            .query("SELECT url, min(id) FROM bigbrotr.relays WHERE has(?, url) GROUP BY url")
            .bind(list)
            .fetch_all()
            .await
            .map_err(ch_error("read the numbers of the relays of an event"))?;
        numbers.extend(rows);
    }
    Ok(numbers)
}

/// The canonical relay of `url` when it is one of `answers`; `NoRelay` for one that collect did not read up to their
/// instant.
async fn collected(
    reads: &Reads<'_>,
    url: &RelayUrl,
    answers: &[Answer],
) -> Result<String, LookupError> {
    reads.door.finds(url)?;
    let url = url.as_str().to_owned();
    let relays = reads.canonical_relays(&[&url]).await?;
    let relay = relays.get(&url).unwrap_or(&url);
    let found = answers.iter().find(|a| a.relay == *relay);
    found.map(|a| a.relay.clone()).ok_or(LookupError::NoRelay)
}
