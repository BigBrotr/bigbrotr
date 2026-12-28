//! What the relays hold of an author (docs/spec/api.md#res-author): on how many relays each event of the last 90 days was
//! seen, and what the relays did with the events that the author asked to delete.

use std::collections::BTreeMap;

use bigbrotr_core::doc::{
    DeletionRequest, DeletionRequests, DeletionTarget, MissingWord, RelaysBucket, RelaysPerEvent,
};
use bigbrotr_core::policy::RESTRICTED;
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::pg::rows::marked_day::Locator;
use clickhouse::Row;
use serde::Deserialize;

use super::Author;
use crate::presence::DELETION;
use crate::provenance::{Days, is_in};

/// The events of `relays_per_event`: the newest of the 90 days (start value).
const EVENTS: usize = 2_000;
/// The requests of `deletions`: the newest (start value).
const REQUESTS: usize = 20;
/// The targets of a request that are looked up (start value).
const TARGETS: usize = 10;

/// The events that so many relays were seen holding, 0 where the record names none.
#[derive(Debug, Row, Deserialize)]
struct Held {
    relays: u32,
    events: u64,
    of_events: u64,
    declared: u64,
    on_no_declared: u64,
}

/// A request, with the name and the value of its first `e` and `a` tags.
#[derive(Debug, Row, Deserialize)]
struct Request {
    id: String,
    created_at: u64,
    level: String,
    named: u64,
    targets: Vec<(String, String)>,
    requests: u64,
}

/// What the record says of the event that the tag at the place `at` names.
#[derive(Debug, Row, Deserialize)]
struct Since {
    at: u32,
    event: String,
    kind: u16,
    not_returned: u64,
    still_served: u64,
    not_known: u64,
}

impl Author<'_> {
    /// The events of the 90 days before the end of the insert day `day` by the number of relays that hold them, or why they
    /// are not counted.
    pub(super) async fn relays_per_event(
        &self,
        day: Option<u16>,
        one_time_key: bool,
    ) -> Result<Result<RelaysPerEvent, MissingWord>, LookupError> {
        let Some(day) = day else {
            return Ok(Err(MissingWord::NotYet));
        };
        if one_time_key {
            return Ok(Err(MissingWord::NotMeasured));
        }
        let reads = async {
            let off: Vec<Days> = self.q.unrecorded_days(self.rest).await?;
            let is_off = match off.is_empty() {
                true => "false".to_owned(),
                false => is_in("min(ins)", &off),
            };
            let sql = include_str!("../../sql/author_relays.sql")
                .replace("{P}", &self.key)
                .replace("{T}", &day.to_string())
                .replace("{N}", &EVENTS.to_string())
                .replace("{OFF}", &is_off)
                .replace("{RESTRICTED}", &restricted());
            self.q
                .read::<Held>(&sql, "relays per event of the author", self.rest)
                .await
        };
        match self.rest.within(reads).await {
            Err(e) if e.limit().is_some() => Ok(Err(MissingWord::OverBudget)),
            rows => {
                let held = per_event(&rows?);
                Ok(if held.events > 0 && held.not_recorded == held.events {
                    Err(MissingWord::NotRecorded)
                } else if held.events == 0 && self.q.never_collects(&[]) {
                    Err(MissingWord::NotCollected)
                } else {
                    Ok(held)
                })
            }
        }
    }

    /// The newest requests to delete, with what the relays did since, or why that is not known.
    pub(super) async fn deletions(
        &self,
    ) -> Result<Result<DeletionRequests, MissingWord>, LookupError> {
        match self.rest.within(self.requests()).await {
            Err(e) if e.limit().is_some() => Ok(Err(MissingWord::OverBudget)),
            found => found,
        }
    }

    async fn requests(&self) -> Result<Result<DeletionRequests, MissingWord>, LookupError> {
        let of = format!(
            "FROM bigbrotr.events WHERE kind = {DELETION} AND pubkey = {}",
            self.key
        );
        let sql = format!(
            "WITH arrayMap(t -> (t[1], t[2]), arrayFilter(t -> t[1] IN ('e', 'a') AND length(t) >= 2, \
                                                          argMax(tags, ver))) AS names \
             SELECT lower(hex(e.id)) AS request, created_at, toString(argMax(level, ver)) AS at_level, \
                    length(names) AS named, arraySlice(names, 1, {TARGETS}) AS targets, \
                    assumeNotNull((SELECT uniqExact(created_at, id) {of})) AS requests \
             FROM bigbrotr.events AS e WHERE kind = {DELETION} AND pubkey = {} AND (created_at, id) IN ( \
               SELECT created_at, id {of} GROUP BY created_at, id ORDER BY created_at DESC, id LIMIT {REQUESTS}) \
             GROUP BY created_at, e.id ORDER BY created_at DESC, e.id",
            self.key
        );
        let sql = format!(
            "SELECT request AS id, created_at, at_level AS level, named, targets, requests FROM ({sql})"
        );
        let requests: Vec<Request> = self
            .q
            .read(&sql, "deletion requests of the author", self.rest)
            .await?;
        if requests.is_empty() && self.q.never_collects(&[DELETION]) {
            return Ok(Err(MissingWord::NotCollected));
        }
        let Some(since) = self.since(&requests).await? else {
            return Ok(Err(MissingWord::NotMeasured));
        };
        let place = |n: usize, t: usize| u32::try_from(n * TARGETS + t).unwrap_or(u32::MAX);
        let target = |n, (t, (_, value)): (usize, &(String, String))| {
            let of = since.get(&place(n, t));
            DeletionTarget {
                target: value.clone(),
                event: of.map(|s| s.event.clone()),
                kind: of.map(|s| s.kind),
                not_returned: of.map(|s| s.not_returned),
                still_served: of.map(|s| s.still_served),
                not_known: of.map(|s| s.not_known),
            }
        };
        let item = |(n, r): (usize, &Request)| DeletionRequest {
            id: r.id.clone(),
            created_at: r.created_at,
            named: (r.level != "meta").then_some(r.named),
            targets: r.targets.iter().enumerate().map(|t| target(n, t)).collect(),
        };
        Ok(Ok(DeletionRequests {
            requests: requests.first().map_or(0, |r| r.requests),
            items: requests.iter().enumerate().map(item).collect(),
        }))
    }

    /// What the relays did with the events that the tags of `requests` name, by the place of the tag; `None` where an id
    /// has no row and `id_index` can lack one.
    async fn since(
        &self,
        requests: &[Request],
    ) -> Result<Option<BTreeMap<u32, Since>>, LookupError> {
        let tags = requests.iter().enumerate().flat_map(|(n, r)| {
            let of = r.targets.iter().enumerate();
            of.map(move |(t, (name, value))| {
                // In hex, as it is text of a stranger inside a statement.
                let value = hex::encode(value);
                format!(
                    "({}, '{name}', '{value}', {})",
                    n * TARGETS + t,
                    r.created_at
                )
            })
        });
        let tags: Vec<String> = tags.collect();
        if tags.is_empty() {
            return Ok(Some(BTreeMap::new()));
        }
        let sql = include_str!("../../sql/author_deletions.sql")
            .replace("{P}", &self.key)
            .replace("{TARGETS}", &format!("[{}]", tags.join(", ")))
            .replace("{RESTRICTED}", &restricted());
        let look = async || {
            let coordination = self.q.coordination.lock().await;
            coordination
                .look(Locator::IdIndex)
                .await
                .map_err(LookupError::Store)
        };
        let before = look().await?;
        let rows: Vec<Since> = self
            .q
            .read(&sql, "relays after the requests of the author", self.rest)
            .await?;
        if rows.len() < tags.len() && before.proves_miss(&look().await?).is_err() {
            return Ok(None);
        }
        Ok(Some(rows.into_iter().map(|row| (row.at, row)).collect()))
    }
}

/// The kinds of the `restricted` set as SQL: no number of the two parts counts one (docs/spec/api.md#outbox-counted).
fn restricted() -> String {
    let kinds: Vec<String> = RESTRICTED.iter().map(|k| k.0.to_string()).collect();
    format!("({})", kinds.join(", "))
}

fn per_event(rows: &[Held]) -> RelaysPerEvent {
    let recorded = || rows.iter().filter(|r| r.relays > 0);
    RelaysPerEvent {
        events: rows.iter().map(|r| r.events).sum(),
        of_events: rows.iter().map(|r| r.of_events).max().unwrap_or(0),
        not_recorded: rows
            .iter()
            .filter(|r| r.relays == 0)
            .map(|r| r.events)
            .sum(),
        buckets: recorded()
            .map(|r| RelaysBucket {
                relays_min: r.relays,
                relays_max: r.relays,
                events: r.events,
            })
            .collect(),
        on_one_relay: recorded().filter(|r| r.relays == 1).map(|r| r.events).sum(),
        declared: Some(recorded().map(|r| r.declared).sum()),
        on_no_declared: Some(recorded().map(|r| r.on_no_declared).sum()),
    }
}
