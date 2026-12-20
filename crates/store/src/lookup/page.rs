//! `bigbrotr.sightings/1` (docs/spec/api.md#res-sightings) and the presence summary of an event: the words of
//! `bb.presence_of` (every relay that collect read up to the instant) and `bb.presence` (one relay), the rows of
//! `bb.sightings_of`, and the session of each sighting.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    AbsentWord, Missing, MissingWord, Presence, PresenceCounts, Proof, ProofSession, Provenance,
    SeenWord, Sighting, SightingsDoc, SightingsFormat, UnknownByReason, UnknownReason, UnknownWord,
};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::{Access, EventId, Method};
use serde::{Deserialize, Serialize};

use super::{Body, LookupError, Reads};
use crate::{Error, ch_error};

/// The items of a page: by default the relays that served or announced the event, else the absent or the unknown
/// ones (the parameter `presence` of docs/spec/api.md#res-sightings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    Seen,
    Absent,
    Unknown,
}

impl Word {
    fn name(self) -> &'static str {
        match self {
            Word::Seen => "seen",
            Word::Absent => "absent",
            Word::Unknown => "unknown",
        }
    }
}

/// What a page lists, as its cursors bind it: the event, the word, and the instant when the caller gives one (a walk
/// with no instant follows `as_of`).
pub(super) struct Filter {
    id: String,
    word: Word,
    at_ms: Option<i64>,
}

/// The cursor of docs/spec/api.md#pagination: the sort key of the last item given and the hash of the filter.
#[derive(Serialize, Deserialize)]
struct Cursor {
    k: Key,
    f: String,
}

/// The sort key of an item: (first time seen, relay, method, source) for `served` and `announced`, the relay for the
/// others. One page holds one of the two forms.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
enum Key {
    Seen(i64, String, String, u16),
    Other(String),
}

impl Filter {
    pub(super) fn of(id: &EventId, word: Word, at_ms: Option<i64>) -> Filter {
        Filter {
            id: hex::encode(id.0),
            word,
            at_ms,
        }
    }

    /// The first 8 bytes of BLAKE3 over the canonical JSON of the filter (keys in their order, no space), as 16
    /// lower-case hex characters. The values are hex, a word and a number: none needs an escape.
    fn hash(&self) -> String {
        let at = self
            .at_ms
            .map_or(String::new(), |t| format!("\"at_ms\":{t},"));
        let json = format!(
            "{{{at}\"id\":\"{}\",\"presence\":\"{}\"}}",
            self.id,
            self.word.name()
        );
        hex::encode(
            blake3::hash(json.as_bytes())
                .as_bytes()
                .get(..8)
                .unwrap_or_default(),
        )
    }

    /// `next`: base64url with no padding of `{"k", "f"}`, in this order.
    fn cursor(&self, k: Key) -> String {
        let c = Cursor { k, f: self.hash() };
        // numbers and strings: serde_json has no error to give for them
        b64url(&serde_json::to_vec(&c).unwrap_or_default())
    }

    /// The key of a cursor of a page of this filter; `Cursor` for any other text.
    fn key(&self, cursor: &str) -> Result<Key, LookupError> {
        let c: Cursor = from_b64url(cursor)
            .and_then(|json| serde_json::from_slice(&json).ok())
            .ok_or(LookupError::Cursor)?;
        let form = matches!(
            (self.word, &c.k),
            (Word::Seen, Key::Seen(..)) | (Word::Absent | Word::Unknown, Key::Other(_))
        );
        if c.f == self.hash() && form {
            Ok(c.k)
        } else {
            Err(LookupError::Cursor)
        }
    }
}

const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url with no padding (RFC 4648, section 5).
fn b64url(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .zip([16u32, 8, 0])
            .fold(0u32, |n, (b, shift)| n | (u32::from(*b) << shift));
        for shift in [18u32, 12, 6, 0].into_iter().take(chunk.len() + 1) {
            let six = usize::try_from((n >> shift) & 63).unwrap_or_default();
            out.extend(B64URL.get(six).map(|c| char::from(*c)));
        }
    }
    out
}

/// The bytes of a base64url text with no padding, as `b64url` writes it; `None` for any other text.
fn from_b64url(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let six = u32::try_from(B64URL.iter().position(|b| *b == c)?).ok()?;
        // acc keeps at most 13 bits that count: fewer than 8 left, and 6 new
        acc = ((acc << 6) | six) & 0x3fff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    // a text of 4n + 1 characters leaves 6 bits; the encoder leaves fewer, all zero
    (bits < 6 && acc & ((1 << bits) - 1) == 0).then_some(out)
}

/// One row of `bb.sightings_of`: a canonical relay, method, access and source.
#[derive(clickhouse::Row, Deserialize)]
pub(super) struct Row {
    relay_url: String,
    pub(super) method: String,
    access: String,
    pub(super) src: u16,
    pub(super) first_seen_ms: i64,
    delay_ms: Option<i64>,
}

/// The sighting that proves `served` or `announced` (the proof of `bb.presence`).
#[derive(Clone, Debug, Deserialize)]
pub(super) struct First {
    method: Method,
    access: Access,
    src: u16,
}

/// The word of one relay with what proves it.
#[derive(Clone, Debug)]
pub(super) enum Seen {
    Served(First),
    Announced(First),
    Absent { as_of_ms: i64, proof: ProofSession },
    Unknown(UnknownReason),
}

/// One row of `bb.presence_of` or `bb.presence`.
#[derive(Clone, Debug)]
pub(super) struct Answer {
    pub(super) relay: String,
    pub(super) seen: Seen,
}

#[derive(clickhouse::Row, Deserialize)]
struct WordRow {
    relay_url: String,
    presence: String,
    reason: String,
    absent_as_of: Option<i64>,
    proof: String,
}

#[derive(Deserialize)]
struct SightingProof {
    sighting: First,
}

#[derive(Deserialize)]
struct SessionProof {
    session: ProofSession,
}

const WORDS: &str =
    "relay_url, presence, reason, toUnixTimestamp64Milli(absent_as_of) AS absent_as_of, proof";

/// `at` of the presence views: Unix seconds with three decimals, as a string. ClickHouse reads a bare number into
/// `DateTime64(3)` by its digits (26.8: `999999999` as seconds, `1796860000000` as milliseconds, `0` refused), and
/// this form exactly. An instant before 1970 is 1970.
fn instant(at_ms: i64) -> String {
    let ms = at_ms.max(0);
    format!("'{}.{:03}'", ms / 1000, ms % 1000)
}

fn bad(view: &'static str, detail: String) -> LookupError {
    LookupError::Row { view, detail }
}

impl WordRow {
    fn answer(self, view: &'static str) -> Result<Answer, LookupError> {
        let first = |proof: &str| {
            serde_json::from_str::<SightingProof>(proof)
                .map(|p| p.sighting)
                .map_err(|e| bad(view, format!("proof {proof}: {e}")))
        };
        let seen = match (self.presence.as_str(), self.reason.as_str()) {
            ("served", "") => Seen::Served(first(&self.proof)?),
            ("announced", "") => Seen::Announced(first(&self.proof)?),
            ("absent", "") => {
                let proof = serde_json::from_str::<SessionProof>(&self.proof)
                    .map_err(|e| bad(view, format!("proof {}: {e}", self.proof)))?
                    .session;
                let as_of_ms = self
                    .absent_as_of
                    .ok_or_else(|| bad(view, "absent with no absent_as_of".to_owned()))?;
                Seen::Absent { as_of_ms, proof }
            }
            ("unknown", reason) => Seen::Unknown(match reason {
                "not_asked" => UnknownReason::NotAsked,
                "refused" => UnknownReason::Refused,
                "not_provable" => UnknownReason::NotProvable,
                "restricted_kind" => UnknownReason::RestrictedKind,
                "removed" => UnknownReason::Removed,
                other => return Err(bad(view, format!("reason {other}"))),
            }),
            (word, reason) => return Err(bad(view, format!("word {word} reason {reason}"))),
        };
        Ok(Answer {
            relay: self.relay_url,
            seen,
        })
    }
}

/// The rows of `bb.sightings_of` for `id`.
pub(super) async fn seen(reads: &Reads<'_>, id: &str) -> Result<Vec<Row>, Error> {
    reads
        .query(&format!(
            "SELECT relay_url, method, access, src, toUnixTimestamp64Milli(first_seen) AS first_seen_ms, delay_ms \
             FROM bb.sightings_of(id = '{id}') ORDER BY relay_url, method, access, src"
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the sightings of the event"))
}

/// The words of `id` at `at_ms` on every relay that collect read up to then (`bb.presence_of`).
pub(super) async fn answers(
    reads: &Reads<'_>,
    id: &str,
    at_ms: i64,
) -> Result<Vec<Answer>, LookupError> {
    let rows: Vec<WordRow> = reads
        .query(&format!(
            "SELECT {WORDS} FROM bb.presence_of(id = '{id}', at = {}) ORDER BY relay_url",
            instant(at_ms)
        ))
        .fetch_all()
        .await
        .map_err(ch_error("read the presence of the event"))?;
    rows.into_iter()
        .map(|r| r.answer("bb.presence_of"))
        .collect()
}

/// The presence summary of `answers`: the four words over the collected relays, `unknown` by reason; `stopped` is
/// `null` before the audit (v0.5).
pub(super) fn summary(answers: &[Answer]) -> Result<Presence, LookupError> {
    let mut c = PresenceCounts {
        relays: crate::count(answers.len()),
        served: 0,
        announced: 0,
        absent: 0,
        stopped: None,
        unknown: 0,
        stopped_by_cause: None,
        unknown_by_reason: UnknownByReason {
            not_asked: 0,
            refused: 0,
            not_provable: 0,
            restricted_kind: 0,
            removed: 0,
        },
    };
    for a in answers {
        match &a.seen {
            Seen::Served(_) => c.served += 1,
            Seen::Announced(_) => c.announced += 1,
            Seen::Absent { .. } => c.absent += 1,
            Seen::Unknown(reason) => {
                c.unknown += 1;
                let r = &mut c.unknown_by_reason;
                *match reason {
                    UnknownReason::NotAsked => &mut r.not_asked,
                    UnknownReason::Refused => &mut r.refused,
                    UnknownReason::NotProvable => &mut r.not_provable,
                    UnknownReason::RestrictedKind => &mut r.restricted_kind,
                    UnknownReason::Removed => &mut r.removed,
                } += 1;
            }
        }
    }
    Presence::try_from(c).map_err(|e| bad("bb.presence_of", e.to_string()))
}

fn method(text: &str) -> Result<Method, LookupError> {
    match text {
        "live" => Ok(Method::Live),
        "req" => Ok(Method::Req),
        "neg" => Ok(Method::Neg),
        "import" => Ok(Method::Import),
        other => Err(bad("bb.sightings_of", format!("method {other}"))),
    }
}

/// One `served` or `announced` item: a relay, method and source, with the first time seen over its accesses.
struct Item {
    relay: String,
    word: SeenWord,
    method: Method,
    src: u16,
    first_seen_ms: i64,
    delay_ms: Option<i64>,
}

/// The `served` and `announced` items of `rows` at `at_ms`: one per relay, method and source of a relay whose word
/// is one of the two, with the first time seen up to `at_ms`.
fn items(rows: &[Row], answers: &[Answer], at_ms: i64) -> Result<Vec<Item>, LookupError> {
    let mut out: BTreeMap<(String, String, u16), Item> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.first_seen_ms <= at_ms) {
        let word = match answers
            .iter()
            .find(|a| a.relay == r.relay_url)
            .map(|a| &a.seen)
        {
            Some(Seen::Served(_)) => SeenWord::Served,
            Some(Seen::Announced(_)) => SeenWord::Announced,
            _ => continue,
        };
        let key = (r.relay_url.clone(), r.method.clone(), r.src);
        let item = Item {
            relay: r.relay_url.clone(),
            word,
            method: method(&r.method)?,
            src: r.src,
            first_seen_ms: r.first_seen_ms,
            delay_ms: r.delay_ms,
        };
        match out.get(&key) {
            Some(old) if old.first_seen_ms <= item.first_seen_ms => {}
            _ => {
                out.insert(key, item);
            }
        }
    }
    Ok(out.into_values().collect())
}

/// The session of each item: the session of its relay (any address of it) and method that was open at its first
/// time seen, the one that started last when two were; 0 when none was (an imported sighting has no session here).
async fn sessions(reads: &Reads<'_>, items: &[Item]) -> Result<Vec<u64>, Error> {
    let (Some(from), Some(to)) = (
        items.iter().map(|i| i.first_seen_ms).min(),
        items.iter().map(|i| i.first_seen_ms).max(),
    ) else {
        return Ok(Vec::new());
    };
    let relays: Vec<&str> = items.iter().map(|i| i.relay.as_str()).collect();
    let rows: Vec<(String, String, u64, i64, i64, bool)> = reads
        .query(
            "SELECT r.url, toString(s.method), s.id, toUnixTimestamp64Milli(s.started), \
               toUnixTimestamp64Milli(s.ended), s.status = 'open' \
             FROM bigbrotr.sessions AS s FINAL \
             INNER JOIN (SELECT id, argMax(url, discovered_at) AS url FROM bigbrotr.relays GROUP BY id) AS r \
                     ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay) \
             WHERE has(?, r.url) AND s.started <= fromUnixTimestamp64Milli(?) \
               AND (s.status = 'open' OR s.ended >= fromUnixTimestamp64Milli(?)) \
             SETTINGS do_not_merge_across_partitions_select_final = 1",
        )
        .bind(relays)
        .bind(to)
        .bind(from)
        .fetch_all()
        .await
        .map_err(ch_error("read the sessions of the sightings"))?;
    Ok(items
        .iter()
        .map(|i| {
            rows.iter()
                .filter(|(relay, m, _, started, ended, open)| {
                    *relay == i.relay
                        && m == i.method.as_str()
                        && *started <= i.first_seen_ms
                        && (*open || *ended >= i.first_seen_ms)
                })
                .max_by_key(|(_, _, id, started, _, _)| (*started, *id))
                .map_or(0, |(_, _, id, _, _, _)| *id)
        })
        .collect())
}

fn seen_items(items: Vec<Item>, sessions: Vec<u64>) -> Vec<Sighting> {
    items
        .into_iter()
        .zip(sessions)
        .map(|(i, session)| Sighting::Seen {
            relay: i.relay,
            presence: i.word,
            method: i.method,
            src: i.src,
            first_seen_ms: i.first_seen_ms,
            delay_ms: i.delay_ms,
            session,
            transitions: Vec::new(),
        })
        .collect()
}

fn other_item(a: &Answer) -> Option<Sighting> {
    match &a.seen {
        Seen::Absent { as_of_ms, proof } => Some(Sighting::Absent {
            relay: a.relay.clone(),
            presence: AbsentWord::Absent,
            absent_as_of_ms: *as_of_ms,
            proof: Proof::Session { session: *proof },
        }),
        Seen::Unknown(reason) => Some(Sighting::Unknown {
            relay: a.relay.clone(),
            presence: UnknownWord::Unknown,
            reason: *reason,
        }),
        Seen::Served(_) | Seen::Announced(_) => None,
    }
}

/// The key of an item in the order of its page.
fn key(item: &Sighting) -> Key {
    match item {
        Sighting::Seen {
            relay,
            method,
            src,
            first_seen_ms,
            ..
        } => Key::Seen(
            *first_seen_ms,
            relay.clone(),
            method.as_str().to_owned(),
            *src,
        ),
        Sighting::Absent { relay, .. } | Sighting::Unknown { relay, .. } => {
            Key::Other(relay.clone())
        }
    }
}

/// The page of `filter` of the event `body` at `at_ms`: at most `limit` items, at least 1 (a page of none would give
/// a `next` that a walk follows for ever), after the item of the cursor `after`.
pub(super) async fn sightings(
    reads: &Reads<'_>,
    body: &Body,
    at_ms: i64,
    filter: &Filter,
    limit: usize,
    after: Option<&str>,
) -> Result<SightingsDoc, LookupError> {
    let (word, limit) = (filter.word, limit.max(1));
    let after = after.map(|c| filter.key(c)).transpose()?;
    let provenance = reads.provenance(body).await?;
    let as_of_ms = reads.as_of().await?;
    let empty = |provenance, presence, missing| SightingsDoc {
        format: SightingsFormat::V1,
        at_ms,
        items: Vec::new(),
        provenance,
        presence,
        missing: Missing(missing),
        next: None,
        plan: super::Plan::IdIndex.as_str().to_owned(),
        as_of_ms,
    };
    if provenance == Provenance::Off {
        let missing = vec![("presence".to_owned(), MissingWord::NotRecorded)];
        return Ok(empty(Provenance::Off, None, missing));
    }
    let answers = answers(reads, &body.id, at_ms).await?;
    let presence = summary(&answers)?;
    let mut all: Vec<Sighting> = match word {
        Word::Seen => {
            let mut items = items(&seen(reads, &body.id).await?, &answers, at_ms)?;
            items.sort_by(|a, b| {
                (a.first_seen_ms, &a.relay, a.method.as_str(), a.src).cmp(&(
                    b.first_seen_ms,
                    &b.relay,
                    b.method.as_str(),
                    b.src,
                ))
            });
            let sessions = sessions(reads, &items).await?;
            seen_items(items, sessions)
        }
        Word::Absent | Word::Unknown => answers
            .iter()
            .filter(|a| match word {
                Word::Absent => matches!(a.seen, Seen::Absent { .. }),
                _ => matches!(a.seen, Seen::Unknown(_)),
            })
            .filter_map(other_item)
            .collect(),
    };
    if let Some(after) = &after {
        all.retain(|i| key(i) > *after);
    }
    all.truncate(limit.saturating_add(1));
    let next = (all.len() > limit)
        .then(|| all.get(limit - 1).map(|last| filter.cursor(key(last))))
        .flatten();
    all.truncate(limit);
    let mut doc = empty(Provenance::All, Some(presence), Vec::new());
    doc.items = all;
    doc.next = next;
    Ok(doc)
}

/// The item of the relay `relay` at `at_ms`, from `bb.presence` (`lookup::presence`).
pub(super) async fn one(
    reads: &Reads<'_>,
    body: &Body,
    relay: &RelayUrl,
    at_ms: i64,
) -> Result<Sighting, LookupError> {
    let rows: Vec<WordRow> = reads
        .query(&format!(
            "SELECT {WORDS} FROM bb.presence(relay_url = {{relay:String}}, id = '{}', at = {})",
            body.id,
            instant(at_ms)
        ))
        .param("relay", relay.as_str())
        .fetch_all()
        .await
        .map_err(ch_error("read the presence on one relay"))?;
    let answer = match rows.into_iter().next() {
        Some(row) => row.answer("bb.presence")?,
        None => return Err(LookupError::NoRelay),
    };
    let first = match &answer.seen {
        Seen::Served(f) | Seen::Announced(f) => f.clone(),
        _ => return other_item(&answer).ok_or(LookupError::NoRelay),
    };
    let rows = seen(reads, &body.id).await?;
    let mut items = items(&rows, std::slice::from_ref(&answer), at_ms)?;
    // The proof is one row of the view: its method and source, over its accesses.
    let access = match first.access {
        Access::Anon => "anon",
        Access::Auth => "auth",
    };
    let proven = rows.iter().any(|r| {
        r.relay_url == answer.relay
            && r.method == first.method.as_str()
            && r.access == access
            && r.src == first.src
    });
    items.retain(|i| proven && i.method == first.method && i.src == first.src);
    let sessions = sessions(reads, &items).await?;
    seen_items(items, sessions)
        .into_iter()
        .next()
        .ok_or_else(|| {
            bad(
                "bb.sightings_of",
                format!("no row for the proof of {}", answer.relay),
            )
        })
}
