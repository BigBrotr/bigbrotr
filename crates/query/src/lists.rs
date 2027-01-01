//! The events of a filter, the newest first. What an event can be found by, its pubkey, its kind and each of its tags, is a
//! row of the table `lists`, each list in the order of time. Three rules give every page:
//!
//! 1. One list leads, the shortest; the others are asked at its times.
//! 2. A list of one value, or a short one, is read from its end: the engine stops when the page is full. Else the last
//!    hour is read, and then each time 16 times as much. After a second the page ends, short, with its `next`.
//! 3. A list proves nothing: the event itself says whether the filter holds (`events`).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::str::FromStr;
use std::time::Instant;

use bigbrotr_core::EventId;
use bigbrotr_core::clock;
use bigbrotr_core::doc::Sought;
use bigbrotr_core::filter::Filter;
use bigbrotr_core::time::Date;
use bigbrotr_store::locator::{Locator, short_key};
use clickhouse::Row;
use serde::Deserialize;

use crate::reader::Reader;
use crate::search::Question;
use crate::stored::{self, Conditions, Kept, Mark, Read, Stored, Version, among};
use crate::{Budget, Query, ReadError};

/// A list with so many rows or fewer is read whole.
const SHORT: u64 = 100_000;
/// A list with more rows is not counted event by event. An event whose rows were written twice has both until a merge, and
/// only `FINAL` counts it once: 960 ms for a list of 24 million rows, which it reads whole, where the index alone gives the
/// number of rows in 4 ms.
pub(crate) const EXACT: u64 = 5_000_000;
/// The first step back in time, in seconds, and how much longer each next one is.
const STEP: u64 = 3_600;
const LONGER: u64 = 16;
/// The first step of a search by words alone: the index is opened part by part, and a part holds days.
const WORDS_STEP: u64 = 10 * 86_400;
/// After this part of the time of its request a page ends with the events that it has: a second for a visitor.
const LONG: u32 = 5;

/// The place of an event, as a row of a list has it: the start of the key of `events`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Row, Deserialize)]
pub(crate) struct Key {
    pub(crate) created_at: u64,
    pub(crate) kind: u16,
    pub(crate) pk4: [u8; 4],
    pub(crate) id4: [u8; 4],
}

/// A copy on a relay.
#[derive(Row, Deserialize)]
struct Copied {
    created_at: u64,
    id: EventId,
}

/// What a relay has of some events: their time and their whole id. A key has the start of an id alone, and a stranger can
/// make an event with the same start and the same time.
pub(crate) struct There(HashSet<(u64, EventId)>);

impl There {
    /// Those of `keys` whose event can be there.
    pub(crate) fn keys(&self, keys: &mut Vec<Key>) {
        let starts: HashSet<(u64, [u8; 4])> =
            self.0.iter().map(|(at, id)| (*at, start(id))).collect();
        keys.retain(|key| starts.contains(&(key.created_at, key.id4)));
    }

    pub(crate) fn has(&self, event: &impl Version) -> bool {
        self.0.contains(&(event.key().created_at, event.id()))
    }
}

/// The keys of one step of a walk.
struct Step {
    keys: Vec<Key>,
    /// The last one, when there are more.
    last: Option<(u64, [u8; 4])>,
    /// For the keys that come from a relay.
    there: Option<There>,
}

/// The number of some events, by what `By` says, in its order.
#[derive(Debug)]
pub(crate) struct Numbers {
    pub(crate) each: Vec<(u64, u64)>,
    /// They are rows of a list: an event whose rows were written twice can count twice.
    pub(crate) is_about: bool,
}

impl Numbers {
    pub(crate) fn sum(&self) -> u64 {
        self.each.iter().map(|(_, n)| n).sum()
    }
}

/// The columns of `Key`.
const KEY: &str = "created_at, kind, pk4, id4";

/// Where a page ends: behind this event, in the order of `created_at` from the newest, then of the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub created_at: u64,
    pub id: EventId,
}

impl Place {
    /// Before every id that starts with `id4`.
    fn before(created_at: u64, id4: [u8; 4]) -> Place {
        let start = u32::from_be_bytes(id4);
        let Some(start) = start.checked_sub(1) else {
            return Place {
                created_at: created_at.saturating_add(1),
                id: EventId([0xff; 32]),
            };
        };
        let mut id = [0xff; 32];
        id[..4].copy_from_slice(&start.to_be_bytes());
        Place {
            created_at,
            id: EventId(id),
        }
    }

    pub(crate) fn of(event: &impl Version) -> Place {
        Place {
            created_at: event.key().created_at,
            id: event.id(),
        }
    }

    /// Whether `event` comes after this place.
    pub(crate) fn is_before(&self, event: &impl Version) -> bool {
        let event = Place::of(event);
        (Reverse(event.created_at), event.id) > (Reverse(self.created_at), self.id)
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.created_at, hex::encode(self.id.0))
    }
}

impl FromStr for Place {
    type Err = ();

    fn from_str(text: &str) -> Result<Place, ()> {
        let (at, id) = text.split_once('-').ok_or(())?;
        let id = hex::decode(id).ok().and_then(|id| id.try_into().ok());
        Ok(Place {
            created_at: at.parse().map_err(|_| ())?,
            id: EventId(id.ok_or(())?),
        })
    }
}

/// Which events of a filter a reader gets now.
#[derive(Clone, Copy, Debug)]
pub struct Page {
    /// Those behind this place.
    pub after: Option<Place>,
    pub limit: usize,
    /// Their texts have about so many bytes together, or they are one event.
    pub bytes: u64,
}

/// Some events, the newest first. `next`: where the next ones begin; only `None` says that there are no more.
#[derive(Debug)]
pub struct Found<T = Stored> {
    pub events: Vec<T>,
    pub next: Option<Place>,
}

/// What a count goes by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    All,
    Kind,
    /// Days since 1970-01-01, of the time that the author wrote.
    Day,
    /// As 202701.
    Month,
}

impl By {
    fn of_a_key(self) -> &'static str {
        match self {
            By::All => "0",
            By::Kind => "kind",
            By::Day => "intDiv(created_at, 86400)",
            By::Month => "toYYYYMM(toDateTime(least(created_at, 4294967295), 'UTC'))",
        }
    }

    fn of(self, event: &impl Version) -> u64 {
        let Key {
            created_at, kind, ..
        } = event.key();
        let day = created_at / 86_400;
        match self {
            By::All => 0,
            By::Kind => kind.into(),
            By::Day => day,
            By::Month => {
                let month = Date::from_days(i64::try_from(day).unwrap_or(0)).month_start();
                month.to_string()[..7].replace('-', "").parse().unwrap_or(0)
            }
        }
    }
}

/// The list of some values of one name, as the condition of its rows.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Named {
    name: char,
    condition: String,
    /// Its rows stand in the order of time.
    is_one: bool,
    /// All values of a tag.
    is_any: bool,
}

impl Named {
    fn new(name: char, values: &[String]) -> Named {
        let values_are = match values {
            [] => String::new(),
            values => format!(" AND value IN ({})", values.join(", ")),
        };
        Named {
            name,
            condition: format!("name = '{name}'{values_are}"),
            is_one: values.len() == 1,
            is_any: values.is_empty() && name != ':',
        }
    }

    fn kinds(f: &Filter) -> Named {
        let kinds = f.kinds.iter().map(|kind| format!("'{kind}'"));
        Named::new(':', &kinds.collect::<Vec<_>>())
    }

    /// Each event of `f` stands in every one of these. Kinds stand beside another list, in its rows.
    fn of(f: &Filter) -> Vec<Named> {
        let text = |value: &String| format!("unhex('{}')", hex::encode(value));
        let tags = f.tags.iter();
        let mut lists: Vec<Named> = tags
            .map(|(name, values)| Named::new(*name, &values.iter().map(text).collect::<Vec<_>>()))
            .collect();
        if !f.authors.is_empty() {
            let starts = f
                .authors
                .iter()
                .map(|key| format!("unhex('{}')", hex::encode(&key.0[..8])));
            lists.push(Named::new('.', &starts.collect::<Vec<_>>()));
        }
        if lists.is_empty() {
            lists.push(Named::kinds(f));
        }
        lists
    }
}

/// A stretch of time, both ends included, and the group of rows that it starts behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stretch {
    from: u64,
    to: u64,
    /// In the last second: only from this start of an id on.
    at: Option<[u8; 4]>,
}

impl Stretch {
    fn condition(self) -> String {
        let time = match self.to {
            u64::MAX => format!("created_at >= {}", self.from),
            to => format!("created_at BETWEEN {} AND {to}", self.from),
        };
        match self.at {
            Some(id4) => format!(
                "{time} AND NOT (created_at = {} AND id4 < unhex('{}'))",
                self.to,
                hex::encode(id4)
            ),
            None => time,
        }
    }
}

/// How far back the next read goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Steps {
    /// `None`: to the start, as the engine stops by itself.
    length: Option<u64>,
    since: u64,
}

impl Steps {
    fn stretch(self, now: u64, to: u64, at: Option<[u8; 4]>) -> Stretch {
        // an author can sign a year to come: with no end the first step has them all
        let from = self.length.map_or(0, |length| {
            to.min(now.max(self.since)).saturating_sub(length)
        });
        Stretch {
            from: from.max(self.since),
            to,
            at,
        }
    }

    fn longer(self) -> Steps {
        Steps {
            length: self.length.map(|length| length.saturating_mul(LONGER)),
            ..self
        }
    }
}

/// Where the keys of a page come from.
enum Lead {
    /// The first of these leads.
    Lists(Vec<Named>),
    /// The copies that were found on a relay, by the numbers of its URLs.
    Relay(String),
    /// The index of words.
    Words,
}

impl Query {
    /// The URLs of the relay of `f`, as a condition of a table with `relay_url_id`. `None`: `f` names no relay.
    pub(crate) async fn urls_of(
        &self,
        f: &Filter,
        budget: Budget,
    ) -> Result<Option<String>, ReadError> {
        Reader::new(self, Sought::Event, budget).urls_of(f).await
    }
}

impl Reader<'_> {
    /// The events of `f`: a page of them, which can be short, or empty, and have a `next`.
    pub(crate) async fn list<T: Version>(
        self,
        f: &Filter,
        kept: Kept,
        page: Page,
    ) -> Result<Found<T>, ReadError> {
        let found = self.walk(f, kept, page).await;
        found.map_err(|e| with_less(e, f))
    }

    async fn walk<T: Version>(
        self,
        f: &Filter,
        kept: Kept,
        page: Page,
    ) -> Result<Found<T>, ReadError> {
        let words = f.words.as_deref().map(Question::parse).transpose()?;
        if words.is_some() {
            self.query.can_search(f).await?;
        }
        let Page { after, limit, .. } = page;
        let of = Conditions::new(f, kept, words.as_ref()).behind(after.as_ref());
        if limit == 0 {
            return Ok(Found {
                events: Vec::new(),
                next: None,
            });
        }
        if !f.ids.is_empty() {
            let read: Read<T> = self.by_ids(&f.ids, &of, page.bytes).await?;
            let full = read.ends();
            let mut events = read.events;
            if let Some(relay) = self.relay_of(f).await? {
                let keys: Vec<Key> = events.iter().map(Version::key).collect();
                let there = self.found_there(&relay, &keys).await?;
                events.retain(|event| there.has(event));
            }
            return Ok(cut(events, limit, full));
        }
        // the copies of a relay lead to their events by the ids
        let index = match is_relay_alone(f) {
            true => Locator::Ids,
            false => Locator::Lists,
        };
        let before = self.query.look(index).await?;
        before.complete()?;
        let (lead, relay, mut steps) = self.lead(f, words.is_some()).await?;
        let now = now_s();
        let began = Instant::now();
        let mut to = after.map_or(f.until.unwrap_or(u64::MAX), |after| after.created_at);
        let mut at = after.map(|after| start(&after.id));
        let mut events: Vec<T> = Vec::new();
        let mut bytes = page.bytes;
        // one over the limit says whether there are more, and one group can be cut
        let mut most = limit + 2;
        loop {
            let stretch = steps.stretch(now, to, at);
            let Step {
                mut keys,
                last: cut_at,
                mut there,
            } = self.keys(&lead, f, words.as_ref(), stretch, most).await?;
            // the keys behind the last one can share its start: they begin the next step
            keys.retain(|key| Some((key.created_at, key.id4)) != cut_at);
            if let (Some(relay), Lead::Lists(_) | Lead::Words) = (&relay, &lead) {
                let found = self.found_there(relay, &keys).await?;
                found.keys(&mut keys);
                there = Some(found);
            }
            let read = self.events(&keys, &of, bytes).await?;
            let full = read.ends();
            bytes = bytes.saturating_sub(read.bytes);
            let is_there = |event: &T| there.as_ref().is_none_or(|there| there.has(event));
            events.extend(read.events.into_iter().filter(is_there));
            if full.is_some() {
                self.query.missed(&before).await?;
                return Ok(cut(events, limit, full));
            }
            let goes_on = match cut_at {
                Some((created_at, id4)) => {
                    // so many rows with one start: a longer read gets over them
                    if (to, at) == (created_at, Some(id4)) {
                        most *= 4;
                    }
                    (to, at) = (created_at, Some(id4));
                    true
                }
                None if stretch.from <= steps.since => false,
                None => {
                    (to, at) = (stretch.from - 1, None);
                    steps = steps.longer();
                    true
                }
            };
            let is_late = began.elapsed() > self.rest.budget.max_time / LONG;
            if goes_on && events.len() <= limit && !is_late {
                continue;
            }
            self.query.missed(&before).await?;
            // the last id of the second before, or the one before the group that begins the next step
            let reached = goes_on.then(|| match at {
                Some(id4) => Place::before(to, id4),
                None => Place {
                    created_at: to.saturating_add(1),
                    id: EventId([0xff; 32]),
                },
            });
            return Ok(cut(events, limit, reached));
        }
    }

    /// Rule 1, and the first step of rule 2.
    async fn lead(
        self,
        f: &Filter,
        has_words: bool,
    ) -> Result<(Lead, Option<String>, Steps), ReadError> {
        let relay = self.relay_of(f).await?;
        let steps = |length: Option<u64>| Steps {
            length,
            since: f.since.unwrap_or(0),
        };
        let has_list = !f.tags.is_empty() || !f.authors.is_empty();
        if let Some(relay) = relay.as_ref().filter(|_| is_relay_alone(f)) {
            return Ok((Lead::Relay(relay.clone()), None, steps(Some(STEP))));
        }
        let mut lists = Named::of(f);
        if lists.iter().all(|list| list.is_any) {
            lists.push(Named::kinds(f));
        }
        let mut length = None;
        if has_list && (has_words || lists.len() > 1) {
            let mut by_length = self.shortest_first(lists, "1").await?;
            // all values of a tag are in no order of time: of a long one the event itself says whether it has the tag
            by_length.retain(|(length, list)| !list.is_any || *length <= SHORT);
            length = by_length.first().map(|(length, _)| *length);
            lists = by_length.into_iter().map(|(_, list)| list).collect();
        }
        let is_short = length.is_some_and(|length| length <= SHORT);
        if has_words && !is_short {
            return Ok((Lead::Words, relay, steps(Some(WORDS_STEP))));
        }
        let is_read_whole = match length {
            Some(_) => is_short,
            None => lists.first().is_some_and(|list| list.is_one),
        };
        Ok((
            Lead::Lists(lists),
            relay,
            steps((!is_read_whole).then_some(STEP)),
        ))
    }

    /// The lists with their numbers of rows at `time`, which the index knows.
    async fn shortest_first(
        self,
        lists: Vec<Named>,
        time: &str,
    ) -> Result<Vec<(u64, Named)>, ReadError> {
        let each = lists.iter().map(|list| {
            format!(
                "ifNull((SELECT count() FROM bigbrotr.lists WHERE {} AND {time}), 0)",
                list.condition
            )
        });
        let sql = format!("SELECT [{}]", each.collect::<Vec<_>>().join(", "));
        let rows: Vec<Vec<u64>> = self.rows("lengths of the lists", &sql).await?;
        let lengths = rows.into_iter().next().unwrap_or_default();
        let mut lists: Vec<(u64, Named)> = lengths.into_iter().zip(lists).collect();
        lists.sort_by_key(|(length, _)| *length);
        Ok(lists)
    }

    /// The newest `most` keys of `f` in a stretch of time.
    async fn keys(
        self,
        lead: &Lead,
        f: &Filter,
        words: Option<&Question>,
        stretch: Stretch,
        most: usize,
    ) -> Result<Step, ReadError> {
        let time = stretch.condition();
        let sql = match lead {
            Lead::Lists(lists) => format!(
                "SELECT DISTINCT {KEY} FROM bigbrotr.lists WHERE {} ORDER BY created_at DESC, id4 LIMIT {most}",
                rows_of(lists, f, &time)
            ),
            Lead::Relay(relay) => return self.keys_on(relay, f, stretch, most).await,
            Lead::Words => format!(
                "SELECT DISTINCT created_at, kind, pk4, {} AS id4 \
                 FROM bigbrotr.events WHERE {} AND {time}{}{} ORDER BY created_at DESC, id4 LIMIT {most}",
                short_key("id", 4),
                words.map(Question::in_index).unwrap_or_default(),
                beside_kinds(f),
                beside_authors(f)
            ),
        };
        let keys: Vec<Key> = self.rows("keys of the events", &sql).await?;
        let last = keys.last().filter(|_| keys.len() == most);
        let last = last.map(|last| (last.created_at, last.id4));
        Ok(Step {
            keys,
            last,
            there: None,
        })
    }

    /// The same of the copies on `relay`.
    async fn keys_on(
        self,
        relay: &str,
        f: &Filter,
        stretch: Stretch,
        most: usize,
    ) -> Result<Step, ReadError> {
        let kinds = beside_kinds(f);
        let time = stretch.condition().replace("id4", &short_key("id", 4));
        let sql = format!(
            "SELECT DISTINCT created_at, id FROM bigbrotr.copy_changes \
             WHERE {relay} AND {time}{kinds} ORDER BY created_at DESC, id LIMIT {most}"
        );
        let copies: Vec<Copied> = self.rows("copies on the relay", &sql).await?;
        let last = copies.last().filter(|_| copies.len() == most);
        let last = last.map(|copy| (copy.created_at, start(&copy.id)));
        let keys = self.keys_of(copies.iter().map(|copy| &copy.id)).await?;
        let there = copies.into_iter().map(|copy| (copy.created_at, copy.id));
        Ok(Step {
            keys,
            last,
            there: Some(There(there.collect())),
        })
    }

    /// The keys of some ids, and of others that start as one of them. The caller looks whether the index has all.
    pub(crate) async fn keys_of(
        self,
        ids: impl IntoIterator<Item = &EventId>,
    ) -> Result<Vec<Key>, ReadError> {
        let starts = ids
            .into_iter()
            .map(|id| format!("unhex('{}')", hex::encode(&id.0[..8])));
        let starts: BTreeSet<String> = starts.collect();
        if starts.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT DISTINCT created_at, kind, pk4, {} AS id4 \
             FROM bigbrotr.ids WHERE id8 IN ({})",
            short_key("id8", 4),
            among(starts.iter())
        );
        self.rows("places of the events", &sql).await
    }

    /// What was found on `relay` at `keys`.
    pub(crate) async fn found_there(self, relay: &str, keys: &[Key]) -> Result<There, ReadError> {
        if keys.is_empty() {
            return Ok(There(HashSet::new()));
        }
        let of = keys
            .iter()
            .map(|key| format!("({}, unhex('{}'))", key.created_at, hex::encode(key.id4)));
        let sql = format!(
            "SELECT DISTINCT created_at, id FROM bigbrotr.copy_changes \
             WHERE {} AND {relay} AND (created_at, {}) IN ({})",
            stored::at_times(keys.iter().map(|key| (key.kind, key.created_at))),
            short_key("id", 4),
            of.collect::<Vec<_>>().join(", ")
        );
        let there: Vec<Copied> = self.rows("copies on the relay", &sql).await?;
        let there = there.into_iter().map(|copy| (copy.created_at, copy.id));
        Ok(There(there.collect()))
    }

    /// The copies of the relay of `f`, as a condition of `copy_changes`.
    pub(crate) async fn relay_of(self, f: &Filter) -> Result<Option<String>, ReadError> {
        let urls = self.urls_of(f).await?;
        Ok(urls.map(|urls| format!("change_number = 0 AND {urls}")))
    }

    async fn urls_of(self, f: &Filter) -> Result<Option<String>, ReadError> {
        let Some(relay) = &f.relay else {
            return Ok(None);
        };
        let canonical = self.query.canonical(relay, self.rest).await;
        let (number, _) = canonical.map_err(|e| self.refused(e))?;
        let sql = format!(
            "SELECT DISTINCT id FROM bigbrotr.relay_urls \
             WHERE dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(id), id) = {number}"
        );
        let urls: Vec<u32> = self.rows("URLs of the relay", &sql).await?;
        let urls: Vec<String> = urls.iter().map(u32::to_string).collect();
        Ok(Some(format!("relay_url_id IN ({})", urls.join(", "))))
    }

    /// How many events `f` has, by `by`. The lists say it and no event is read, so a pubkey is known there by its first 8
    /// bytes, which nobody can make again. Words, a relay and ids are in no list: they are counted in the record.
    pub(crate) async fn count(self, f: &Filter, by: By) -> Result<Numbers, ReadError> {
        if !f.ids.is_empty() {
            let page = Page {
                after: None,
                limit: f.ids.len(),
                bytes: u64::MAX,
            };
            let found: Found<Mark> = Box::pin(self.list(f, Kept::Any, page)).await?;
            let mut counts = BTreeMap::new();
            for event in found.events {
                *counts.entry(by.of(&event)).or_default() += 1;
            }
            return Ok(Numbers {
                each: counts.into_iter().collect(),
                is_about: false,
            });
        }
        let time = Stretch {
            from: f.since.unwrap_or(0),
            to: f.until.unwrap_or(u64::MAX),
            at: None,
        };
        let time = time.condition();
        let has_lists = f.words.is_none() && !is_relay_alone(f);
        let before = match has_lists {
            true => Some(self.query.look(Locator::Lists).await?),
            false => None,
        };
        let lists = match has_lists {
            true => self.shortest_first(Named::of(f), &time).await?,
            false => Vec::new(),
        };
        let length = lists.first().map_or(0, |(length, _)| *length);
        let lists: Vec<Named> = lists.into_iter().map(|(_, list)| list).collect();
        let mut is_about = false;
        let (number, rows) = match (f.words.as_deref(), self.relay_of(f).await?) {
            (Some(words), relay) => {
                let words = Question::parse(words)?;
                self.query.can_search(f).await?;
                let of = format!(
                    "bigbrotr.events WHERE {} AND {}{}",
                    words.in_index(),
                    Conditions::new(f, Kept::Any, Some(&words)),
                    beside_authors(f)
                );
                let of = match relay {
                    Some(relay) => format!(
                        "bigbrotr.copy_changes WHERE {relay} AND {time} AND (created_at, id) IN (SELECT created_at, id FROM {of})"
                    ),
                    None => of,
                };
                ("uniqExact(id)", of)
            }
            (None, Some(relay)) => {
                let kinds = beside_kinds(f);
                let of = format!("bigbrotr.copy_changes WHERE {relay} AND {time}{kinds}");
                let of = match has_lists {
                    true => format!(
                        "{of} AND (created_at, kind, {}) IN \
                         (SELECT created_at, kind, id4 FROM bigbrotr.lists WHERE {})",
                        short_key("id", 4),
                        counted_rows(&lists, f, &time)
                    ),
                    false => of,
                };
                ("uniqExact(id)", of)
            }
            (None, None) => {
                // an event has a row for each of its values, and only of a tag it can have two
                let is_twice = lists
                    .first()
                    .is_some_and(|list| !list.is_one && ![':', '.'].contains(&list.name));
                is_about = !is_twice && length > self.query.exact;
                let rows = counted_rows(&lists, f, &time);
                let of = match (is_twice, is_about) {
                    (true, _) => {
                        format!("(SELECT DISTINCT {KEY} FROM bigbrotr.lists WHERE {rows})")
                    }
                    (_, true) => format!("bigbrotr.lists WHERE {rows}"),
                    _ => format!("bigbrotr.lists FINAL WHERE {rows}"),
                };
                ("count()", of)
            }
        };
        let sql = format!(
            "SELECT toUInt64({}) AS of, {number} FROM {rows} GROUP BY of ORDER BY of",
            by.of_a_key()
        );
        let each = self.rows("count of the events", &sql).await?;
        if let Some(before) = before {
            self.query.missed(&before).await?;
        }
        Ok(Numbers { each, is_about })
    }
}

/// Whether only the copies of a relay lead to the events of `f`.
fn is_relay_alone(f: &Filter) -> bool {
    f.relay.is_some() && f.tags.is_empty() && f.authors.is_empty() && f.words.is_none()
}

/// The condition of the rows of the first list whose events stand in the others too. Of a pubkey the rows have 4 bytes: who
/// reads the events compares the rest there.
fn rows_of(lists: &[Named], f: &Filter, time: &str) -> String {
    let others = |list: &&Named| ![':', '.'].contains(&list.name);
    joined(lists, others, f, time)
}

/// The same for who reads no event: the list of the pubkey is asked too.
fn counted_rows(lists: &[Named], f: &Filter, time: &str) -> String {
    joined(lists, |_| true, f, time)
}

fn joined(lists: &[Named], is_asked: impl Fn(&&Named) -> bool, f: &Filter, time: &str) -> String {
    let Some((lead, others)) = lists.split_first() else {
        return "0".to_owned();
    };
    let kinds = if lead.name == ':' {
        String::new()
    } else {
        beside_kinds(f)
    };
    let authors = if lead.name == '.' {
        String::new()
    } else {
        beside_authors(f)
    };
    let lead = format!("{} AND {time}{kinds}{authors}", lead.condition);
    let others = others.iter().filter(is_asked).map(|list| {
        format!(
            " AND ({KEY}) IN (SELECT {KEY} FROM bigbrotr.lists WHERE {} AND {time} \
             AND created_at IN (SELECT created_at FROM bigbrotr.lists WHERE {lead}))",
            list.condition
        )
    });
    let others: String = others.collect();
    lead.clone() + &others
}

fn beside_kinds(f: &Filter) -> String {
    match f.kinds.as_slice() {
        [] => String::new(),
        kinds => format!(" AND kind IN ({})", among(kinds.iter())),
    }
}

fn beside_authors(f: &Filter) -> String {
    if f.authors.is_empty() {
        return String::new();
    }
    let starts: BTreeSet<String> = f
        .authors
        .iter()
        .map(|key| format!("unhex('{}')", hex::encode(&key.0[..4])))
        .collect();
    format!(" AND pk4 IN ({})", among(starts.iter()))
}

fn start(id: &EventId) -> [u8; 4] {
    let mut start = [0; 4];
    start.copy_from_slice(&id.0[..4]);
    start
}

/// The first `limit` of `events`. `reached`: where the read stopped before the end.
pub(crate) fn cut<T: Version>(
    mut events: Vec<T>,
    limit: usize,
    reached: Option<Place>,
) -> Found<T> {
    let next = match events.get(limit.saturating_sub(1)) {
        Some(last) if events.len() > limit => Some(Place::of(last)),
        _ => reached,
    };
    events.truncate(limit);
    Found { events, next }
}

/// A question that reads too much says what `f` does not name yet.
fn with_less(mut e: ReadError, f: &Filter) -> ReadError {
    if let ReadError::QueryTooBroad { fix, .. } = &mut e {
        let ways = [
            (f.authors.is_empty(), "add authors"),
            (f.tags.is_empty(), "add a tag"),
            (f.since.is_none(), "add since"),
        ];
        let ways = ways.into_iter().filter(|(is_open, _)| *is_open);
        fix.splice(0..0, ways.map(|(_, way)| way.to_owned()));
    }
    e
}

fn now_s() -> u64 {
    u64::try_from(clock::now_ms() / 1_000).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(length: Option<u64>, since: u64) -> Steps {
        Steps { length, since }
    }

    // Property: how far back each read goes: a list that the engine ends by itself is read to `since`; else an hour, then
    // 16 and 256 hours behind what was read, never before `since`; events of a time to come are in the first read, and a
    // filter whose end is past starts there. Source of truth: the table.
    #[test]
    fn how_far_back() {
        const NOW: u64 = 1_800_000_000;
        for (length, since, to, from) in [
            (None, 0, u64::MAX, 0),
            (None, 500, u64::MAX, 500),
            (Some(STEP), 0, u64::MAX, NOW - 3_600),
            (Some(STEP), 0, 1_000_000, 996_400),
            (Some(STEP), NOW - 60, u64::MAX, NOW - 60),
            (Some(STEP), 0, 100, 0),
        ] {
            let stretch = steps(length, since).stretch(NOW, to, None);
            assert_eq!(
                (stretch.from, stretch.to),
                (from, to),
                "{length:?} {since} {to}"
            );
        }
        let longer = steps(Some(STEP), 0).longer();
        assert_eq!(longer.length, Some(57_600));
        assert_eq!(longer.longer().length, Some(921_600));
        assert_eq!(steps(None, 0).longer().length, None);
    }

    // Property: a place is the same after it was text, and another text is none. Source of truth: the values here.
    #[test]
    fn a_place_as_text() {
        let place = Place {
            created_at: 1_800_000_000,
            id: EventId([0xab; 32]),
        };
        assert_eq!(place.to_string().parse(), Ok(place));
        for wrong in ["", "5", "5-", "x-00", "5-00ff"] {
            assert_eq!(wrong.parse::<Place>(), Err(()), "{wrong}");
        }
    }
}
