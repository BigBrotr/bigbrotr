//! Events by their keys. An event can lie in the record twice until a merge, as a stop had it written again. So the newest
//! row is taken first, and only then the filter is asked of it.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Display;

use bigbrotr_core::doc::{ProblemField, Sought};
use bigbrotr_core::filter::Filter;
use bigbrotr_core::nip19::Input;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_pages::event::Signed;
use bigbrotr_store::locator::{Locator, short_key};
use bigbrotr_store::partition::{any_of, partition};
use bigbrotr_store::versions::can_be_newest;
use clickhouse::{Row, RowOwned, RowRead};
use serde::Deserialize;

use crate::lists::{Key, Place};
use crate::reader::{Reader, whole};
use crate::search::Question;
use crate::{ReadError, invalid};

/// So many keys go in one statement: its text stays under the 256 KiB of `max_query_size`.
const AT_ONCE: usize = 2_000;
/// The rows of an address that are looked at first, and how many times as many then: each can be of another pubkey that
/// starts as the right one, or of a version that is written ahead.
const NEWEST: usize = 100;
const MORE: usize = 16;
/// What an event counts for beside its texts, and a value of a tag beside its own.
const EVENT: usize = 300;
const VALUE: usize = 8;

/// The kinds of which a newer version replaces the one before (NIP-01).
const HAS_VERSIONS: &str =
    "(kind IN (0, 3) OR kind BETWEEN 10000 AND 19999 OR kind BETWEEN 30000 AND 39999)";

/// The text of an event; NULL for one whose text is not kept, which `content_len` tells from an empty one.
pub(crate) const CONTENT: &str = "if(content = '' AND content_len > 0, NULL, content) AS content";
/// Only an event whose text is kept: with no text its signature proves nothing.
pub(crate) const WITH_TEXT: &str = "(content != '' OR content_len = 0)";

/// Which stored events an answer has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kept {
    Any,
    /// Those that a relay can serve: with all that their author signed, and no version that is written ahead.
    Whole,
}

/// What a statement reads of an event.
pub(crate) trait Version: RowOwned + RowRead {
    /// Its columns, by the names of `events`.
    fn columns() -> String;
    /// `size`, as an expression over `events`.
    const SIZE: &'static str;

    /// What it takes of the bytes of a page.
    fn size(&self) -> u64;
    fn id(&self) -> EventId;
    fn key(&self) -> Key;
    /// What its versions have in common; `None` for one without.
    fn address(&self) -> Option<Address>;
}

/// Kind, pubkey and, of an addressable event, the value of its first `d` tag.
pub(crate) type Address = (u16, PubKey, String);

fn address(kind: u16, pubkey: PubKey, d: &str) -> Option<Address> {
    match Kind(kind).class()? {
        KindClass::Replaceable => Some((kind, pubkey, String::new())),
        KindClass::Addressable => Some((kind, pubkey, d.to_owned())),
        _ => None,
    }
}

pub(crate) fn key(created_at: u64, kind: u16, pubkey: &PubKey, id: &EventId) -> Key {
    let (mut pk4, mut id4) = ([0; 4], [0; 4]);
    pk4.copy_from_slice(&pubkey.0[..4]);
    id4.copy_from_slice(&id.0[..4]);
    Key {
        created_at,
        kind,
        pk4,
        id4,
    }
}

/// An event as this installation keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct Stored {
    pub id: EventId,
    pub pubkey: PubKey,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    /// `None`: it is not kept.
    pub content: Option<String>,
    /// In hex.
    pub sig: String,
    pub insert_day: u16,
}

impl Version for Stored {
    fn columns() -> String {
        format!("id, pubkey, created_at, kind, tags, {CONTENT}, lower(hex(sig)) AS sig, insert_day")
    }

    const SIZE: &'static str =
        "300 + length(content) + arraySum(t -> arraySum(v -> 8 + length(v), t), tags)";

    fn size(&self) -> u64 {
        let of_tags = self.tags.iter().flatten().map(|value| VALUE + value.len());
        let content = self.content.as_ref().map_or(0, String::len);
        whole(EVENT + content + of_tags.sum::<usize>())
    }

    fn id(&self) -> EventId {
        self.id
    }

    fn key(&self) -> Key {
        key(self.created_at, self.kind, &self.pubkey, &self.id)
    }

    fn address(&self) -> Option<Address> {
        address(self.kind, self.pubkey, self.d())
    }
}

impl Stored {
    /// The value of its first `d` tag.
    pub fn d(&self) -> &str {
        let d = self
            .tags
            .iter()
            .find(|tag| tag.first().is_some_and(|name| name == "d"));
        d.and_then(|tag| tag.get(1)).map_or("", String::as_str)
    }

    /// The JSON object of NIP-01.
    pub fn json(self) -> String {
        // texts and numbers are always one
        serde_json::to_string(&self.signed()).unwrap_or_default()
    }

    pub fn signed(self) -> Signed {
        Signed {
            id: hex::encode(self.id.0),
            pubkey: hex::encode(self.pubkey.0),
            created_at: self.created_at,
            kind: self.kind,
            tags: self.tags,
            content: self.content,
            sig: self.sig,
        }
    }

    /// The event of NIP-01; `None` for one that is not kept whole.
    pub(crate) fn event(&self) -> Option<Event> {
        Some(Event {
            id: self.id,
            pubkey: self.pubkey,
            created_at: self.created_at,
            kind: Kind(self.kind),
            tags: self.tags.clone(),
            content: self.content.clone()?,
            sig: hex::decode(&self.sig).ok()?.try_into().ok()?,
        })
    }
}

/// An event without what it says.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub(crate) struct Mark {
    pub(crate) id: EventId,
    pub(crate) pubkey: PubKey,
    pub(crate) created_at: u64,
    pub(crate) kind: u16,
    pub(crate) d: String,
}

impl Version for Mark {
    fn columns() -> String {
        "id, pubkey, created_at, kind, arrayFirst(t -> t[1] = 'd', tags)[2] AS d".to_owned()
    }

    const SIZE: &'static str = "300";

    fn size(&self) -> u64 {
        whole(EVENT)
    }

    fn id(&self) -> EventId {
        self.id
    }

    fn key(&self) -> Key {
        key(self.created_at, self.kind, &self.pubkey, &self.id)
    }

    fn address(&self) -> Option<Address> {
        address(self.kind, self.pubkey, &self.d)
    }
}

/// A row of the list of a `d`: its value in hex, and the key.
#[derive(Row, Deserialize)]
struct OfAddress {
    d: String,
    created_at: u64,
    kind: u16,
    pk4: [u8; 4],
    id4: [u8; 4],
}

/// Some events at their keys. `is_cut`: they have all the bytes that they may have, and there can be more behind them.
pub(crate) struct Read<T> {
    pub(crate) events: Vec<T>,
    pub(crate) bytes: u64,
    pub(crate) is_cut: bool,
}

impl<T: Version> Read<T> {
    /// The place behind which the next read goes on, where the bytes ended this one.
    pub(crate) fn ends(&self) -> Option<Place> {
        let last = self.events.last().filter(|_| self.is_cut)?;
        Some(Place::of(last))
    }
}

/// What an event itself must say, as a condition of `events`.
pub struct Conditions(String);

impl Display for Conditions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Conditions {
    pub fn new(f: &Filter, kept: Kept, words: Option<&Question>) -> Conditions {
        let text = |value: &String| format!("unhex('{}')", hex::encode(value));
        let mut all = vec!["1".to_owned()];
        if kept == Kept::Whole {
            all.push(format!(
                "(content_len = 0 OR content != '') AND ({} OR NOT {HAS_VERSIONS})",
                can_be_newest("created_at", "insert_day")
            ));
        }
        if !f.ids.is_empty() {
            all.push(format!("id IN ({})", hexes(f.ids.iter().map(|id| &id.0))));
        }
        if !f.authors.is_empty() {
            all.push(format!(
                "pubkey IN ({})",
                hexes(f.authors.iter().map(|key| &key.0))
            ));
        }
        if !f.kinds.is_empty() {
            all.push(format!("kind IN ({})", among(f.kinds.iter())));
        }
        all.extend(f.since.map(|since| format!("created_at >= {since}")));
        all.extend(f.until.map(|until| format!("created_at <= {until}")));
        all.extend(f.tags.iter().map(|(name, values)| {
            if values.is_empty() {
                return format!("arrayExists(t -> t[1] = '{name}' AND length(t) >= 2, tags)");
            }
            let values: Vec<String> = values.iter().map(text).collect();
            format!(
                "arrayExists(t -> t[1] = '{name}' AND t[2] IN ({}), tags)",
                values.join(", ")
            )
        }));
        all.extend(words.map(Question::in_text));
        Conditions(all.join(" AND "))
    }

    /// Those behind `place` in the order of a page. An event that was given before takes none of the bytes of this one.
    pub(crate) fn behind(self, place: Option<&Place>) -> Conditions {
        let Some(Place { created_at, id }) = place else {
            return self;
        };
        let id = hex::encode(id.0);
        Conditions(format!(
            "{self} AND (created_at < {created_at} OR created_at = {created_at} AND id > unhex('{id}'))"
        ))
    }

    /// Of every event.
    pub(crate) fn none() -> Conditions {
        Conditions("1".to_owned())
    }

    /// Of an event that can be the newest version.
    fn competes() -> Conditions {
        Conditions(can_be_newest("created_at", "insert_day"))
    }
}

pub(crate) fn among<T: Display>(values: impl Iterator<Item = T>) -> String {
    values
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn hexes<'a, const N: usize>(values: impl Iterator<Item = &'a [u8; N]>) -> String {
    among(values.map(|value| format!("unhex('{}')", hex::encode(value))))
}

/// The rows of `events` and `copy_changes` of some events, each by its kind and its time: with its partition named, no part
/// of another is opened.
pub(crate) fn at_times(events: impl IntoIterator<Item = (u16, u64)>) -> String {
    let events: BTreeSet<(u16, u64)> = events.into_iter().collect();
    let times: BTreeSet<u64> = events.iter().map(|(_, at)| *at).collect();
    let partitions = events.iter().map(|(kind, at)| partition(Kind(*kind), *at));
    format!(
        "{} AND created_at IN ({})",
        any_of(partitions),
        among(times.iter())
    )
}

/// The rows of `events` at `keys`.
pub(crate) fn at_keys(keys: &[Key]) -> String {
    let of: BTreeSet<String> = keys
        .iter()
        .map(|key| {
            format!(
                "({}, unhex('{}'), {})",
                key.kind,
                hex::encode(key.pk4),
                key.created_at
            )
        })
        .collect();
    format!(
        "{} AND (kind, pk4, created_at) IN ({}) AND {} IN ({})",
        at_times(keys.iter().map(|key| (key.kind, key.created_at))),
        among(of.iter()),
        short_key("id", 4),
        hexes(keys.iter().map(|key| &key.id4))
    )
}

impl Reader<'_> {
    /// The events at `keys` that say what is asked, the newest first, then by id, until they have `room` bytes.
    pub(crate) async fn events<T: Version>(
        self,
        keys: &[Key],
        of: &Conditions,
        room: u64,
    ) -> Result<Read<T>, ReadError> {
        let mut keys = keys.to_vec();
        keys.sort_by_key(|key| (Reverse(key.created_at), key.id4));
        let mut read = Read {
            events: Vec::new(),
            bytes: 0,
            is_cut: false,
        };
        for keys in keys.chunks(AT_ONCE) {
            let sql = format!(
                "SELECT {} FROM (\
                   SELECT *, {} AS size, sum(size) OVER (ORDER BY created_at DESC, id) AS so_far FROM (\
                     SELECT id, pubkey, created_at, kind, tags, content, sig, insert_day, content_len, search_text, ver \
                     FROM bigbrotr.events WHERE {} ORDER BY created_at DESC, id, ver DESC LIMIT 1 BY id) \
                   WHERE {}) \
                 WHERE so_far - size < {} ORDER BY created_at DESC, id",
                T::columns(),
                T::SIZE,
                at_keys(keys),
                of.0,
                room.saturating_sub(read.bytes)
            );
            let some: Vec<T> = self.rows("events", &sql).await?;
            read.bytes += some.iter().map(T::size).sum::<u64>();
            read.events.extend(some);
            if read.bytes >= room {
                read.is_cut = true;
                break;
            }
        }
        Ok(read)
    }

    /// The events of some ids. `503 index-incomplete` where one is not found and the table of ids can lack it.
    pub(crate) async fn by_ids<T: Version>(
        self,
        ids: &[EventId],
        of: &Conditions,
        room: u64,
    ) -> Result<Read<T>, ReadError> {
        let start = |id: &EventId| {
            let mut start = [0; 8];
            start.copy_from_slice(&id.0[..8]);
            start
        };
        let before = self.query.look(Locator::Ids).await?;
        let keys = self.keys_of(ids).await?;
        let had: HashSet<[u8; 4]> = keys.iter().map(|key| key.id4).collect();
        let lacks: Vec<[u8; 8]> = ids
            .iter()
            .map(start)
            .filter(|id8| !had.iter().any(|id4| id8.starts_with(id4)))
            .collect();
        if !lacks.is_empty() {
            let of = format!("id8 IN ({})", hexes(lacks.iter()));
            let proof = self.query.lacks(&before, &of, self.rest).await;
            proof.map_err(|e| self.refused(e))?;
        }
        let of = Conditions(format!(
            "{of} AND id IN ({})",
            hexes(ids.iter().map(|id| &id.0))
        ));
        self.events(&keys, &of, room).await
    }

    /// One event; `404` for an id that the record does not have.
    pub(crate) async fn by_id(self, id: &EventId) -> Result<Stored, ReadError> {
        let read = self.by_ids(&[*id], &Conditions::none(), u64::MAX).await?;
        match read.events.into_iter().next() {
            Some(event) => Ok(event),
            None => Err(self.query.no_event(Sought::Event).await),
        }
    }

    /// The id that `input` names: of an address that of its newest version.
    pub(crate) async fn named(self, input: &Input) -> Result<EventId, ReadError> {
        let of = match input {
            Input::Event(id) | Input::Hex(id) => return Ok(*id),
            Input::Address(of) => (of.kind.0, of.pubkey, of.d.clone()),
            Input::Author(_) => {
                let reason = "the reference of a pubkey names no event".to_owned();
                return Err(invalid(vec![ProblemField::new("id", reason)]));
            }
        };
        let before = self.query.look(Locator::Lists).await?;
        before.complete()?;
        let newest = self.newest(std::slice::from_ref(&of)).await?;
        self.query.missed(&before).await?;
        match newest.get(&of) {
            Some((_, id)) => Ok(id.0),
            None => Err(self.query.no_event(Sought::Coordinate).await),
        }
    }

    /// Those of `events` that a newer version of the record has replaced.
    pub(crate) async fn replaced<T: Version>(
        self,
        events: &[T],
    ) -> Result<HashSet<EventId>, ReadError> {
        let addresses: BTreeSet<Address> = events.iter().filter_map(T::address).collect();
        let addresses: Vec<Address> = addresses.into_iter().collect();
        let mut newest = HashMap::new();
        for addresses in addresses.chunks(AT_ONCE / 2) {
            newest.extend(self.newest(addresses).await?);
        }
        let is_old = |event: &&T| {
            let of = event.address().and_then(|address| newest.get(&address));
            of.is_some_and(|newest| *newest > (event.key().created_at, Reverse(event.id())))
        };
        Ok(events.iter().filter(is_old).map(T::id).collect())
    }

    /// The newest version of each address, by its time and id: of two of one second the one with the lower id (NIP-01).
    pub(crate) async fn newest(
        self,
        addresses: &[Address],
    ) -> Result<HashMap<Address, (u64, Reverse<EventId>)>, ReadError> {
        let (mut of_d, of_key): (Vec<&Address>, Vec<&Address>) = addresses
            .iter()
            .partition(|(kind, ..)| Kind(*kind).class() == Some(KindClass::Addressable));
        let of_key: Vec<String> = of_key
            .iter()
            .map(|(kind, pubkey, _)| {
                let (start, key) = (hex::encode(&pubkey.0[..4]), hex::encode(pubkey.0));
                format!("({kind}, unhex('{start}'), unhex('{key}'))")
            })
            .collect();
        let mut newest = HashMap::new();
        if !of_key.is_empty() {
            // of an event that came twice the row that a merge keeps says when it came
            let sql = format!(
                "SELECT id, pubkey, created_at, kind, '' AS d FROM bigbrotr.events WHERE (kind, pk4, pubkey) IN ({}) \
                 GROUP BY kind, pubkey, created_at, id HAVING {} ORDER BY created_at DESC, id LIMIT 1 BY kind, pubkey",
                of_key.join(", "),
                can_be_newest("created_at", "argMax(insert_day, ver)")
            );
            let rows: Vec<Mark> = self.rows("newest versions", &sql).await?;
            for row in rows {
                let of = (row.kind, row.pubkey, String::new());
                newest.insert(of, (row.created_at, Reverse(row.id)));
            }
        }
        let mut most = NEWEST;
        while !of_d.is_empty() {
            let asked = of_d.iter().map(|(kind, pubkey, d)| {
                let start = hex::encode(&pubkey.0[..4]);
                format!("(unhex('{}'), {kind}, unhex('{start}'))", hex::encode(d))
            });
            let rows = format!(
                "name = 'd' AND (value, kind, pk4) IN ({})",
                among(asked.collect::<BTreeSet<_>>().iter())
            );
            // the list of the pubkey has 8 bytes of it, which nobody can make again: it takes three times as long, so it
            // is asked only for an address that the first rows do not settle
            let of_pubkey = match most {
                NEWEST => String::new(),
                _ => {
                    let starts = of_d
                        .iter()
                        .map(|(_, pubkey, _)| format!("unhex('{}')", hex::encode(&pubkey.0[..8])));
                    format!(
                        " AND (created_at, kind, pk4, id4) IN (\
                           SELECT created_at, kind, pk4, id4 FROM bigbrotr.lists WHERE name = '.' AND value IN ({}) \
                           AND created_at IN (SELECT created_at FROM bigbrotr.lists WHERE {rows}))",
                        among(starts)
                    )
                }
            };
            let sql = format!(
                "SELECT lower(hex(value)) AS d, created_at, kind, pk4, id4 FROM (SELECT DISTINCT value, created_at, kind, pk4, id4 \
                   FROM bigbrotr.lists WHERE {rows}{of_pubkey}) \
                 ORDER BY created_at DESC, id4 LIMIT {most} BY value, kind, pk4"
            );
            let found: Vec<OfAddress> = self.rows("keys of the versions", &sql).await?;
            let mut of: HashMap<String, HashSet<Key>> = HashMap::new();
            for row in found {
                let key = Key {
                    created_at: row.created_at,
                    kind: row.kind,
                    pk4: row.pk4,
                    id4: row.id4,
                };
                of.entry(row.d).or_default().insert(key);
            }
            let keys: BTreeSet<Key> = of.values().flatten().copied().collect();
            let keys: Vec<Key> = keys.into_iter().collect();
            let competes = Conditions::competes();
            let events = self.events::<Mark>(&keys, &competes, u64::MAX).await?;
            // an event with a second `d` tag stands in that list too, and says nothing of the address of its first one
            let is_here = |event: &Mark| {
                let rows = of.get(&hex::encode(&event.d));
                rows.is_some_and(|rows| rows.contains(&event.key()))
            };
            for event in events.events.into_iter().filter(is_here) {
                let place = (event.created_at, Reverse(event.id));
                let held = newest.entry((event.kind, event.pubkey, event.d));
                let held = held.or_insert(place);
                *held = (*held).max(place);
            }
            // the newest one that was found stands before all that are not here; only an address with none goes on
            of_d.retain(|address| {
                let (kind, pubkey, d) = address;
                let is_row = |key: &&Key| key.kind == *kind && pubkey.0.starts_with(&key.pk4);
                let rows = of.get(&hex::encode(d)).into_iter().flatten();
                !newest.contains_key(*address) && rows.filter(is_row).count() == most
            });
            most *= MORE;
        }
        Ok(newest)
    }
}
