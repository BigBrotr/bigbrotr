//! `bigbrotr.event/1` (docs/spec/api.md#res-event): the body, the current-state facts of its coordinate, the
//! provenance of its insert period, its sighting counts, its presence summary and the author's write relays at its
//! `created_at`.

use std::collections::BTreeSet;
use std::num::NonZeroU64;

use bigbrotr_core::doc::{
    ByMethod, EventBody, EventDoc, EventFormat, EventLinks, EventPresence, Marks, Missing,
    MissingWord, Provenance, SightingCounts, Stored, Verified, VerifiedAt, WriteRelayCounts,
    WriteRelays,
};
use bigbrotr_core::nip19::Coordinate;
use bigbrotr_core::policy::KindClass;
use bigbrotr_core::{Kind, url};

use super::page::{self, Answer, Seen};
use super::{BODY, Body, LookupError, Reads};
use crate::calendar;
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

/// A version whose `created_at` is more than this after its arrival does not compete (docs/spec/data.md#current-state).
const FUTURE_MS: i128 = 86_400_000;
const DAY_MS: i64 = 86_400_000;

/// One stored version of a coordinate, with its arrival.
struct Version {
    body: Body,
    /// `min(first_seen)` over its sightings, or the end of its insert day when it has none.
    arrival_ms: i64,
}

impl Version {
    /// The future rule: a `created_at` more than a day after the arrival does not compete.
    fn competes(&self) -> bool {
        i128::from(self.body.created_at) * 1000 <= i128::from(self.arrival_ms) + FUTURE_MS
    }
}

/// The winner of `versions`: the highest `created_at`, at equal `created_at` the lowest id (NIP-01). Ids are
/// lower-case hex of one length, so their text order is their byte order.
fn winner<'v>(versions: impl Iterator<Item = &'v Version>) -> Option<&'v Version> {
    versions.max_by(|a, b| {
        a.body
            .created_at
            .cmp(&b.body.created_at)
            .then_with(|| b.body.id.cmp(&a.body.id))
    })
}

/// The first `d` tag value, `''` if none; `None` for a body that keeps no tags (`meta`).
fn d_tag(body: &Body) -> Option<&str> {
    if body.level == "meta" {
        return None;
    }
    Some(
        body.tags
            .iter()
            .find(|t| t.first().is_some_and(|n| n == "d"))
            .and_then(|t| t.get(1))
            .map_or("", String::as_str),
    )
}

impl Reads<'_> {
    /// The current version of `c` (docs/spec/data.md#current-state): its versions from the `events` key, the future
    /// rule, then the winner.
    pub(super) async fn current(&self, c: &Coordinate) -> Result<Body, LookupError> {
        let versions = self.versions(c.kind, &hex::encode(c.pubkey.0)).await?;
        let of_c: Vec<&Version> = versions
            .iter()
            .filter(|v| match c.kind.class() {
                Some(KindClass::Addressable) => d_tag(&v.body) == Some(c.d.as_str()),
                _ => true,
            })
            .collect();
        winner(of_c.into_iter().filter(|v| v.competes()))
            .map(|v| v.body.clone())
            .ok_or(LookupError::NotFound)
    }

    /// Every stored version of (kind, pubkey) with its arrival, read from the `events` key (`bb.events_of`) and one
    /// `sightings` key read.
    async fn versions(&self, kind: Kind, pubkey: &str) -> Result<Vec<Version>, Error> {
        let k = kind.0;
        let bodies: Vec<Body> = self
            .query(&format!(
                "SELECT {BODY} FROM bb.events_of(author = '{pubkey}', kinds = [{k}])"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the versions of a coordinate"))?;
        if bodies.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<String> = bodies
            .iter()
            .map(|b| format!("({}, unhex('{}'))", b.created_at, b.id))
            .collect();
        let arrivals: Vec<(String, i64)> = self
            .query(&format!(
                "SELECT lower(hex(id)), toUnixTimestamp64Milli(min(first_seen)) FROM bigbrotr.sightings \
                 WHERE (created_at, id) IN ({}) GROUP BY id",
                keys.join(", ")
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read the arrival of each version"))?;
        Ok(bodies
            .into_iter()
            .map(|body| {
                let arrival_ms = arrivals
                    .iter()
                    .find(|(id, _)| *id == body.id)
                    .map_or((i64::from(body.insert_day) + 1) * DAY_MS, |(_, ms)| *ms);
                Version { body, arrival_ms }
            })
            .collect())
    }

    /// `versions` and `marks.replaced` of `body`: `null` and false for a kind that is neither replaceable nor
    /// addressable, and for an addressable body at `meta`, which keeps no `d`.
    async fn coordinate(&self, body: &Body) -> Result<(Option<NonZeroU64>, bool), Error> {
        let kind = Kind(body.kind);
        let d = match kind.class() {
            Some(KindClass::Replaceable) => None,
            Some(KindClass::Addressable) => match d_tag(body) {
                Some(d) => Some(d),
                None => return Ok((None, false)),
            },
            _ => return Ok((None, false)),
        };
        let versions = self.versions(kind, &body.pubkey).await?;
        let of_c: Vec<&Version> = versions
            .iter()
            .filter(|v| d.is_none() || d_tag(&v.body) == d)
            .collect();
        let count = NonZeroU64::new(crate::count(of_c.len()));
        let replaced =
            winner(of_c.into_iter().filter(|v| v.competes())).is_some_and(|w| w.body.id != body.id);
        Ok((count, replaced))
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

    /// The document of `body` at `at_ms`. `indexed`: the id index holds the event, so the lookup views can read its
    /// sightings and its presence; a scan answer has them `null`.
    pub(super) async fn document(
        &self,
        body: Body,
        at_ms: i64,
        indexed: bool,
    ) -> Result<EventDoc, LookupError> {
        let (versions, replaced) = self.coordinate(&body).await?;
        let provenance = self.provenance(&body).await?;
        let mut missing = Vec::new();
        let (sightings, presence, write_relays) = match provenance {
            Provenance::Off => {
                for field in ["sightings", "presence", "write_relays"] {
                    missing.push((field.to_owned(), MissingWord::NotRecorded));
                }
                (None, None, None)
            }
            Provenance::All if indexed => {
                let rows = page::seen(self, &body.id).await?;
                let answers = page::answers(self, &body.id, at_ms).await?;
                let summary = page::summary(&answers)?;
                let write_relays = self.write_relays(&body, &answers).await?;
                (
                    counts(&rows),
                    Some(EventPresence {
                        at_ms,
                        counts: summary,
                    }),
                    write_relays,
                )
            }
            Provenance::All => (None, None, None),
        };
        let id = body.id.clone();
        Ok(EventDoc {
            format: EventFormat::V1,
            level: stored(&body.level)?,
            verified: Verified {
                id: true,
                sig: true,
                at: VerifiedAt::Admission,
            },
            ins: date(body.insert_day),
            provenance,
            sightings,
            presence,
            write_relays,
            marks: Marks {
                deleted: None,
                expired: None,
                vanished: None,
                replaced,
            },
            versions,
            references: None,
            missing: Missing(missing),
            links: EventLinks {
                sightings: format!("/v1/events/{id}/sightings"),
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

    /// The author's write relays at `created_at` of `body` (docs/spec/api.md#res-event): the kind 10002 version that
    /// held then (the newest competing version at or before it, docs/spec/data.md#current-state), its relays with no
    /// marker or the `write` marker, each as its canonical relay (relay map) and once, with the presence word of the
    /// event there; a declared relay that is not collected at `at_ms` counts `unknown`. `null` when no stored version
    /// held, or it is stored at `meta`. A tag value that the URL rules refuse names no relay and is not counted.
    async fn write_relays(
        &self,
        body: &Body,
        answers: &[Answer],
    ) -> Result<Option<WriteRelays>, LookupError> {
        let versions = self.versions(Kind(10_002), &body.pubkey).await?;
        let held = winner(
            versions
                .iter()
                .filter(|v| v.body.created_at <= body.created_at && v.competes()),
        );
        let Some(list) = held.map(|v| &v.body) else {
            return Ok(None);
        };
        if list.level == "meta" {
            return Ok(None);
        }
        let urls: BTreeSet<String> = list
            .tags
            .iter()
            .filter(|t| t.first().is_some_and(|n| n == "r"))
            .filter(|t| t.get(2).is_none_or(|m| m == "write"))
            .filter_map(|t| t.get(1))
            .filter_map(|u| url::canonical(u).ok())
            .map(|u| u.as_str().to_owned())
            .collect();
        let canonical = self.canonical_relays(&urls).await?;
        let declared: BTreeSet<&str> = urls
            .iter()
            .map(|u| canonical.get(u).map_or(u.as_str(), String::as_str))
            .collect();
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
            match answers.iter().find(|a| a.relay == relay).map(|a| &a.seen) {
                Some(Seen::Served(_)) => c.served += 1,
                Some(Seen::Announced(_)) => c.announced += 1,
                Some(Seen::Absent { .. }) => c.absent += 1,
                Some(Seen::Unknown(_)) | None => c.unknown += 1,
            }
        }
        WriteRelays::try_from(c)
            .map(Some)
            .map_err(|e| LookupError::Row {
                view: "bb.presence_of",
                detail: e.to_string(),
            })
    }

    /// The canonical relay (relay map) of each URL of `urls` that the registry holds.
    async fn canonical_relays(
        &self,
        urls: &BTreeSet<String>,
    ) -> Result<std::collections::BTreeMap<String, String>, Error> {
        if urls.is_empty() {
            return Ok(std::collections::BTreeMap::new());
        }
        let list: Vec<&String> = urls.iter().collect();
        let rows: Vec<(String, String)> = self
            .query("SELECT url, relay FROM bb.relay WHERE has(?, url)")
            .bind(list)
            .fetch_all()
            .await
            .map_err(ch_error("read the canonical relays of the write relays"))?;
        Ok(rows.into_iter().collect())
    }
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

/// `YYYY-MM-DD` of an insert day.
fn date(ins: u16) -> String {
    let (y, m, d) = calendar::civil(u64::from(ins));
    format!("{y:04}-{m:02}-{d:02}")
}
