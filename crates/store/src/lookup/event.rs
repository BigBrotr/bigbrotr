//! `bigbrotr.event/1` (docs/spec/api.md#res-event): the body, the current-state facts of its coordinate, the
//! provenance of its insert period, its sighting counts, its presence summary and the author's write relays at its
//! `created_at`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::num::NonZeroU64;

use bigbrotr_core::doc::{
    ByMethod, EventBody, EventDoc, EventFormat, EventLinks, EventPresence, Marks, Missing,
    MissingWord, Presence, PresenceWord, Provenance, SightingCounts, Stored, Verified, VerifiedAt,
    WriteRelayCounts, WriteRelays,
};
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::time::{End, Time};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Kind, url};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::page::{self, Answer, FirstRelays};
use super::{Body, FOUND, LookupError, Reads, lists};
use crate::calendar;
use crate::locator::Look;
use crate::pg::rows::marked_day::Locator;
use crate::{Error, ch_error};

/// The read path of an answer (docs/spec/api.md#read-paths); informative, as `plan` of every response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    IdIndex,
    Address,
    /// A read of `events` by `created_at` (`event --scan`), with no locator.
    Scan,
}

impl Plan {
    pub fn as_str(self) -> &'static str {
        match self {
            Plan::IdIndex => "id_index",
            Plan::Address => "address",
            Plan::Scan => "scan",
        }
    }
}

/// An event document and the path that found it.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub doc: EventDoc,
    pub plan: Plan,
}

/// The path of the document of the event `id`, 64 hex characters.
pub(super) fn path(id: &str) -> String {
    format!("/v1/events/{id}")
}

/// An event that a lookup found, before the views of its sightings and its presence are read (`Seen`).
#[derive(Clone, Debug)]
pub struct Head {
    pub(super) doc: EventDoc,
    pub(super) plan: Plan,
    /// The first `d` tag: a row at `meta` has it, its document has no tags.
    pub(super) d: String,
    /// The stored versions of the coordinate, where an address found the event: it is the current one.
    pub(super) versions: Option<NonZeroU64>,
    /// The instant of the presence.
    pub(super) at_ms: i64,
    /// The look at `id_index` before the first read through it.
    pub(super) before: Look,
}

impl Head {
    /// The document of the event, without its versions and the parts of `Seen`.
    pub fn doc(&self) -> &EventDoc {
        &self.doc
    }

    pub fn into_doc(self) -> EventDoc {
        self.doc
    }
}

/// The parts of the document of an event that say where it was seen, with the words of those that are missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub(super) sightings: Option<SightingCounts>,
    presence: Option<EventPresence>,
    write_relays: Option<WriteRelays>,
    missing: Vec<(String, MissingWord)>,
}

impl Seen {
    /// Of an event whose relays are not there, for the cause `word`: its insert period has provenance `off`, or a scan
    /// found it.
    pub(super) fn without(word: MissingWord) -> Seen {
        let missing = ["sightings", "presence", "write_relays"];
        Seen {
            missing: missing.map(|field| (field.to_owned(), word)).into(),
            ..Seen::default()
        }
    }

    pub fn presence(&self) -> Option<&Presence> {
        self.presence.as_ref().map(|presence| &presence.counts)
    }

    /// The same where the requests to delete are not known, for the cause `word`.
    #[must_use]
    pub fn without_requests(mut self, word: MissingWord) -> Seen {
        self.presence = self.presence.map(|presence| EventPresence {
            counts: presence.counts.without_requests(),
            ..presence
        });
        let field = "presence.gone_by_cause.deleted".to_owned();
        self.missing.push((field, word));
        self
    }

    /// Puts the parts into `doc`, their words before those that it has.
    pub fn fill(self, doc: &mut EventDoc) {
        doc.sightings = self.sightings;
        doc.presence = self.presence;
        doc.write_relays = self.write_relays;
        doc.missing.0.splice(0..0, self.missing);
    }
}

/// The kind 10002 of an author that held at the time of an event.
struct WriteList {
    id: String,
    created_at: u64,
    /// The URL of each write relay with its canonical relay, which is itself where the registry does not hold it.
    relays: Vec<(RelayUrl, String)>,
}

/// A version whose `created_at` is more than this after its arrival does not compete (docs/spec/data.md#current-state).
const FUTURE_MS: i128 = 86_400_000;
const DAY_MS: i64 = 86_400_000;

/// The versions per read, and the arrivals per statement. The keys of the arrivals go in the query text, which the engine
/// takes up to 262,144 bytes (`max_query_size`); a key takes at most 99 bytes, so 500 take at most 49,500.
const VERSIONS_READ: usize = 500;

/// The bytes of a `d` tag that a statement holds: the tag can be as long as an event, and a statement cannot.
const D_BYTES: usize = 128;

/// One stored version of a coordinate.
#[derive(Clone, Debug, clickhouse::Row, Deserialize)]
struct Version {
    created_at: u64,
    /// Lower-case hex.
    id: String,
    /// Days since 1970-01-01.
    insert_day: u16,
    /// The stored versions of the coordinate.
    versions: u64,
}

/// The versions of (kind, pubkey), or of (kind, pubkey, d).
struct Of<'c> {
    kind: Kind,
    /// Lower-case hex.
    pubkey: &'c str,
    /// Of an addressable kind.
    d: Option<&'c str>,
}

/// The first `d` tag value, `''` if none.
pub(super) fn d_tag(body: &Body) -> &str {
    body.tags
        .iter()
        .find(|t| t.first().is_some_and(|n| n == "d"))
        .and_then(|t| t.get(1))
        .map_or("", String::as_str)
}

/// The condition that `column` is `d`: by its first bytes, which a key takes, and by its hash when it has more.
fn is_d(column: &str, d: &str) -> String {
    let start = d.as_bytes().get(..D_BYTES).unwrap_or(d.as_bytes());
    let is = format!("unhex('{}')", hex::encode(start));
    if d.len() < D_BYTES {
        return format!("{column} = {is}");
    }
    let hash = hex::encode(Sha256::digest(d));
    format!("startsWith({column}, {is}) AND SHA256({column}) = unhex('{hash}')")
}

impl Reads<'_> {
    /// The current version of `c` (docs/spec/data.md#current-state), and the number of its stored versions.
    pub(super) async fn current(
        &self,
        c: &Coordinate,
    ) -> Result<(Body, Option<NonZeroU64>), LookupError> {
        let of = Of {
            kind: c.kind,
            pubkey: &hex::encode(c.pubkey.0),
            d: (c.kind.class() == Some(KindClass::Addressable)).then_some(&c.d),
        };
        let (count, winner) = self.winner(&of, None).await?;
        let winner = winner.ok_or(LookupError::NotFound)?;
        let body = self.version(&of, &winner).await?;
        Ok((body, NonZeroU64::new(count)))
    }

    /// `versions` and `marks.replaced` of the event of `head`.
    pub(super) async fn versions(
        &self,
        head: &Head,
    ) -> Result<(Option<NonZeroU64>, bool), LookupError> {
        match head.versions {
            Some(count) => Ok((Some(count), false)),
            None => self.coordinate(&head.doc.event, &head.d).await,
        }
    }

    /// The body of `version`.
    async fn version(&self, of: &Of<'_>, version: &Version) -> Result<Body, LookupError> {
        self.query(&format!(
            "SELECT {FOUND} FROM bigbrotr.events AS e FINAL \
             WHERE e.kind = {} AND e.pubkey = unhex('{}') AND e.created_at = {} AND e.id = unhex('{}')",
            of.kind.0, of.pubkey, version.created_at, version.id
        ))
        .fetch_optional()
        .await
        .map_err(ch_error("read a version of a coordinate"))?
        .ok_or(LookupError::NotFound)
    }

    /// The number of the stored versions of a coordinate, up to the `created_at` `until`, and the one that wins
    /// (docs/spec/data.md#current-state). One author can have millions of `d` tags of one kind, as a key that signs an
    /// assertion for each user: the locator `tags` finds the times of this one. It says nothing while it is not whole,
    /// and a version with no `d` tag has no row there: then all of the kind is read, by the key of `events`.
    async fn winner(
        &self,
        of: &Of<'_>,
        until: Option<u64>,
    ) -> Result<(u64, Option<Version>), LookupError> {
        let (kind, pubkey) = (of.kind.0, of.pubkey);
        let mut stored = format!("kind = {kind} AND pubkey = unhex('{pubkey}')");
        if let Some(until) = until {
            let _ = write!(stored, " AND created_at <= {until}");
        }
        let Some(d) = of.d else {
            return self.first_competing(&stored).await;
        };
        let _ = write!(
            stored,
            " AND {}",
            is_d("arrayFirst(t -> t[1] = 'd', tags)[2]", d)
        );
        if !d.is_empty() {
            let before = self.door.store.look(Locator::Tags).await?;
            if before.complete().is_ok() {
                let times = format!(
                    "{stored} AND created_at IN (SELECT created_at FROM bigbrotr.tags WHERE name = 'd' AND {} \
                     AND kind = {kind} AND pk4 = substring(unhex('{pubkey}'), 1, 4))",
                    is_d("value", d)
                );
                let found = self.first_competing(&times).await?;
                let after = self.door.store.look(Locator::Tags).await?;
                if before.proves_miss(&after).is_ok() {
                    return Ok(found);
                }
            }
        }
        self.first_competing(&stored).await
    }

    /// The number of the versions that `stored`, a condition on `events`, names, and the first one that competes, from
    /// the highest `created_at` on, at equal `created_at` from the lowest id: its `created_at` is at most a day after its
    /// arrival, `min(first_seen)` over its sightings, or the end of its insert day when it has none
    /// (docs/spec/data.md#current-state). `VERSIONS_READ` at a time, up to that one.
    async fn first_competing(&self, stored: &str) -> Result<(u64, Option<Version>), LookupError> {
        let mut read = 0;
        let mut count = 0;
        loop {
            let chunk: Vec<Version> = self
                .query(&format!(
                    "SELECT v.created_at AS created_at, lower(hex(v.id)) AS id, v.day AS insert_day, \
                            count() OVER () AS versions \
                     FROM (SELECT created_at, id, any(ins) AS day FROM bigbrotr.events WHERE {stored} \
                           GROUP BY created_at, id) AS v \
                     ORDER BY v.created_at DESC, v.id LIMIT {VERSIONS_READ} OFFSET {read}"
                ))
                .fetch_all()
                .await
                .map_err(ch_error("read the versions of a coordinate"))?;
            let Some(first) = chunk.first() else {
                return Ok((count, None));
            };
            count = first.versions;
            let keys: Vec<String> = chunk
                .iter()
                .map(|v| format!("({}, unhex('{}'))", v.created_at, v.id))
                .collect();
            let arrivals: HashMap<String, i64> = self
                .query(&format!(
                    "SELECT lower(hex(id)), toUnixTimestamp64Milli(min(first_seen)) FROM bigbrotr.sightings \
                     WHERE (created_at, id) IN ({}) GROUP BY id",
                    keys.join(", ")
                ))
                .fetch_all::<(String, i64)>()
                .await
                .map_err(ch_error("read the arrival of each version"))?
                .into_iter()
                .collect();
            read += chunk.len();
            let is_last = chunk.len() < VERSIONS_READ;
            let winner = chunk.into_iter().find(|v| {
                let arrival_ms = arrivals
                    .get(&v.id)
                    .copied()
                    .unwrap_or((i64::from(v.insert_day) + 1) * DAY_MS);
                i128::from(v.created_at) * 1000 <= i128::from(arrival_ms) + FUTURE_MS
            });
            if winner.is_some() || is_last {
                return Ok((count, winner));
            }
        }
    }

    /// `versions` and `marks.replaced` of `event`, whose first `d` tag is `d`: `null` and false for a kind that is neither
    /// replaceable nor addressable.
    pub(super) async fn coordinate(
        &self,
        event: &EventBody,
        d: &str,
    ) -> Result<(Option<NonZeroU64>, bool), LookupError> {
        let kind = Kind(event.kind);
        let d = match kind.class() {
            Some(KindClass::Replaceable) => None,
            Some(KindClass::Addressable) => Some(d),
            _ => return Ok((None, false)),
        };
        let pubkey = &event.pubkey;
        let (count, winner) = self.winner(&Of { kind, pubkey, d }, None).await?;
        let replaced = winner.is_some_and(|w| w.id != event.id);
        Ok((NonZeroU64::new(count), replaced))
    }

    /// The provenance of the insert period of `body` (`config_log`, docs/spec/api.md#res-event): `off` when a period
    /// with provenance `off` holds some instant of its insert day (the newest row at or before the day's start, or a
    /// row inside the day) and no sighting of this installation was written on that day.
    pub(super) async fn provenance(&self, body: &Body) -> Result<Provenance, Error> {
        let start = i64::from(body.insert_day) * DAY_MS;
        let periods: Vec<(i64, String)> = self
            .query(
                "SELECT toUnixTimestamp64Milli(at), toString(provenance) FROM bigbrotr.config_log \
                 WHERE at < fromUnixTimestamp64Milli(?) ORDER BY at",
            )
            .bind(start + DAY_MS)
            .fetch_all()
            .await
            .map_err(ch_error("read the provenance periods"))?;
        let first = periods
            .iter()
            .rposition(|(at, _)| *at <= start)
            .unwrap_or(0);
        let off = periods
            .get(first..)
            .unwrap_or_default()
            .iter()
            .any(|(_, p)| p == "off");
        if !off {
            return Ok(Provenance::All);
        }
        // FINAL: each sighting key once, with its least `ins`, at any number of unmerged rows
        // (docs/spec/data.md#exact-counts)
        let recorded: u64 = self
            .query(&format!(
                "SELECT count() FROM bigbrotr.sightings FINAL \
                 WHERE created_at = {} AND id = unhex('{}') AND src = 0 AND ins = {}",
                body.created_at, body.id, body.insert_day
            ))
            .fetch_one()
            .await
            .map_err(ch_error("read the sightings of the insert day"))?;
        Ok(if recorded > 0 {
            Provenance::All
        } else {
            Provenance::Off
        })
    }

    /// The document of `body` without its versions and the parts of `Seen`; `at_ms`: the instant that was asked for.
    pub(super) async fn bare(
        &self,
        body: Body,
        at_ms: Option<i64>,
    ) -> Result<EventDoc, LookupError> {
        let provenance = self.provenance(&body).await?;
        let path = path(&body.id);
        let at = at_ms.map(|ms| Time::At(u64::try_from(ms).unwrap_or(0)).written(End::First));
        Ok(EventDoc {
            format: EventFormat::V1,
            level: stored(&body.level)?,
            verified: Verified {
                id: true,
                sig: true,
                at: VerifiedAt::Admission,
            },
            insert_day: calendar::date(u64::from(body.insert_day)),
            provenance,
            sightings: None,
            presence: None,
            write_relays: None,
            marks: Marks {
                deletion_requested: None,
                expired: None,
                vanish_requested: None,
                replaced: false,
            },
            marks_as_of_ms: None,
            deletion_request: None,
            vanish_request: None,
            versions: None,
            references: None,
            missing: Missing::default(),
            links: EventLinks {
                self_: at.map_or_else(|| path.clone(), |at| format!("{path}?at={at}")),
                relays: format!("{path}/relays"),
            },
            event: EventBody {
                id: body.id,
                pubkey: body.pubkey,
                created_at: body.created_at,
                kind: body.kind,
                tags: (body.level != "meta").then_some(body.tags),
                content: body.content,
                sig: body.sig,
            },
        })
    }

    /// Where `event` was seen up to `at_ms`, from one read of each view; with `first` its first relays too: those with
    /// one of these words, that many.
    pub(super) async fn seen(
        &self,
        event: &EventBody,
        at_ms: i64,
        first: Option<(&[PresenceWord], usize)>,
    ) -> Result<(Seen, FirstRelays), LookupError> {
        let rows = page::seen(self, &event.id).await?;
        let of = (&*event.id, event.kind, &*event.pubkey, event.created_at);
        let answers = page::answers(self, of, at_ms).await?;
        let list = self.write_list(event).await?;
        let seen = Seen {
            sightings: counts(&rows),
            presence: Some(EventPresence {
                at_ms,
                counts: page::summary(&answers)?,
            }),
            write_relays: match &list {
                Some(list) => Some(write_relays(list, &answers)?),
                None => None,
            },
            missing: Vec::new(),
        };
        let Some(first) = first else {
            return Ok((seen, FirstRelays::default()));
        };
        let declared = list.map_or(Vec::new(), |list| list.relays);
        let first = page::first(self, event, (&rows, &answers), at_ms, first, declared).await?;
        Ok((seen, first))
    }

    /// The version of the author's kind 10002 that held at `created_at` of `event` (docs/spec/api.md#res-event): the
    /// newest competing version at or before it (docs/spec/data.md#current-state), with its relays that have no marker
    /// or the `write` marker. `None` when no stored version held, or it is stored at `meta`. A tag value that the URL
    /// rules refuse names no relay and is not counted.
    async fn write_list(&self, event: &EventBody) -> Result<Option<WriteList>, LookupError> {
        let of = Of {
            kind: Kind(10_002),
            pubkey: &event.pubkey,
            d: None,
        };
        let (_, Some(list)) = self.winner(&of, Some(event.created_at)).await? else {
            return Ok(None);
        };
        let list = self.version(&of, &list).await?;
        if list.level == "meta" {
            return Ok(None);
        }
        let urls: BTreeMap<String, RelayUrl> = list
            .tags
            .iter()
            .filter(|t| t.first().is_some_and(|n| n == "r"))
            .filter(|t| t.get(2).is_none_or(|m| m == "write"))
            .filter_map(|t| t.get(1))
            .filter_map(|u| url::canonical(u).ok())
            .map(|u| (u.as_str().to_owned(), u))
            .collect();
        let names: Vec<&str> = urls.keys().map(String::as_str).collect();
        let mut canonical = self.canonical_relays(&names).await?;
        let relays = urls
            .into_iter()
            .map(|(name, url)| (url, canonical.remove(&name).unwrap_or(name)));
        Ok(Some(WriteList {
            id: list.id,
            created_at: list.created_at,
            relays: relays.collect(),
        }))
    }

    /// The canonical relay (relay map) of each URL of `urls` that the registry holds, from the registry and the map alone:
    /// `bb.relay` finds the state and the NIP-11 document of every relay first.
    pub(super) async fn canonical_relays(
        &self,
        urls: &[&str],
    ) -> Result<BTreeMap<String, String>, Error> {
        let mut canonical = BTreeMap::new();
        for list in lists(urls.iter().copied()) {
            let rows: Vec<(String, String)> = self
                .query(
                    "SELECT a.url, r.url FROM (SELECT DISTINCT id, url FROM bigbrotr.relays WHERE has(?, url)) AS a \
                     INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r \
                             ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(a.id), a.id)",
                )
                .bind(list)
                .fetch_all()
                .await
                .map_err(ch_error("read the canonical relay of each URL"))?;
            canonical.extend(rows);
        }
        Ok(canonical)
    }
}

/// The words of the event on the relays of `list`, each canonical relay once; a declared relay that is not collected at
/// the instant counts `unknown`.
fn write_relays(list: &WriteList, answers: &[Answer]) -> Result<WriteRelays, LookupError> {
    let declared: BTreeSet<&str> = list.relays.iter().map(|(_, relay)| &**relay).collect();
    let mut c = WriteRelayCounts {
        relay_list: list.id.clone(),
        list_created_at: list.created_at,
        declared: crate::count(declared.len()),
        served: 0,
        announced: 0,
        absent: 0,
        unknown: 0,
    };
    for relay in declared {
        match answers.iter().find(|a| a.relay == relay).map(|a| a.word) {
            Some(PresenceWord::Served) => c.served += 1,
            Some(PresenceWord::Announced) => c.announced += 1,
            Some(PresenceWord::Absent) => c.absent += 1,
            Some(PresenceWord::Unknown) | None => c.unknown += 1,
        }
    }
    WriteRelays::try_from(c).map_err(|e| LookupError::Row {
        view: "bb.presence_of",
        detail: e.to_string(),
    })
}

/// The sighting counts of the rows of `bb.sightings_of`; `None` when the event has none.
fn counts(rows: &[page::Row]) -> Option<SightingCounts> {
    let first_seen_ms = rows.iter().map(|r| r.first_seen_ms).min()?;
    let first_live_ms = rows
        .iter()
        .filter(|r| r.method == "live" && r.import_id.is_none())
        .map(|r| r.first_seen_ms)
        .min();
    let by = |m: &str| crate::count(rows.iter().filter(|r| r.method == m).count());
    Some(SightingCounts {
        rows: crate::count(rows.len()),
        first_seen_ms,
        first_live_ms,
        by_method: ByMethod {
            live: by("live"),
            req: by("req"),
            neg: by("neg"),
            import: by("import"),
        },
    })
}

fn stored(level: &str) -> Result<Stored, LookupError> {
    match level {
        "full" => Ok(Stored::Full),
        "lean" => Ok(Stored::Lean),
        "meta" => Ok(Stored::Meta),
        other => Err(LookupError::Row {
            view: "bb.event_by_id",
            detail: format!("level {other}"),
        }),
    }
}
