//! `with=relays` (docs/spec/api.md#res-events): the sightings of the events of a page, by the key of `sightings`.

use std::collections::HashMap;

use bigbrotr_core::Method;
use bigbrotr_core::doc::SeenOn;
use clickhouse::Row;
use serde::Deserialize;
use serde::de::IntoDeserializer;
use serde::de::value::Error as Unknown;

use super::{Body, FINAL, Reads, join};
use crate::ReadError;
use crate::filter::Filter;
use crate::provenance::{self, Days};

/// The sightings of one event by one relay and method, of any access and import run, as `bb.sightings_of` has them.
#[derive(Row, Deserialize)]
struct Seen {
    id: String,
    relay: String,
    method: String,
    first_seen_ms: i64,
    /// The insert days of those of this installation.
    days: Vec<u16>,
}

/// The read of the sightings of `rows`.
pub(super) fn read(rows: &[&Body]) -> String {
    let keys = rows
        .iter()
        .map(|b| format!("({}, unhex('{}'))", b.created_at, b.id));
    format!(
        "SELECT lower(hex(s.id)) AS id, r.url AS relay, replaceOne(toString(s.method), '_auth', '') AS method, \
         toUnixTimestamp64Milli(min(s.first_seen)) AS first_seen_ms, groupUniqArrayIf(s.ins, s.src = 0) AS days \
         FROM bigbrotr.sightings AS s FINAL INNER JOIN bigbrotr.relays AS r \
         ON r.id = dictGetOrDefault('bigbrotr.canon', 'canonical', toUInt64(s.relay), s.relay) \
         WHERE (s.created_at, s.id) IN ({}) GROUP BY s.id, r.url, method \
         ORDER BY first_seen_ms, relay, method {FINAL}",
        join(keys)
    )
}

/// Whether nothing says where `body` was seen: it was written on a day of `off`, and no sighting of that day was
/// (docs/spec/api.md#res-event).
fn is_not_recorded(body: &Body, seen: &[Seen], off: &[Days]) -> bool {
    let is_off = |(first, last): &Days| (*first..=*last).contains(&body.ins);
    off.iter().any(is_off) && !seen.iter().any(|s| s.days.contains(&body.ins))
}

impl Reads<'_> {
    /// The relays of each of `rows`, by the first sighting; `None` where provenance was off. `sql` is the `read` of
    /// `rows`, whose estimate is counted.
    pub(super) async fn relays_of(
        &self,
        f: &Filter,
        rows: &[&Body],
        sql: &str,
    ) -> Result<Vec<Option<Vec<SeenOn>>>, ReadError> {
        let off = provenance::days_off(&self.fetch(provenance::STARTS, f).await?);
        let mut of: HashMap<String, Vec<Seen>> = HashMap::new();
        for seen in self.fetch::<Seen>(sql, f).await? {
            of.entry(seen.id.clone()).or_default().push(seen);
        }
        let relays = |body: &&Body| {
            // An id can be on a page by arrival twice.
            let seen = of.get(&body.id).map_or(&[][..], Vec::as_slice);
            if is_not_recorded(body, seen, &off) {
                return Ok(None);
            }
            let item = |s: &Seen| {
                let method: Result<Method, Unknown> =
                    Method::deserialize(s.method.as_str().into_deserializer());
                let method = method.map_err(|e| ReadError::Row {
                    view: "sightings",
                    detail: e.to_string(),
                })?;
                Ok(SeenOn {
                    relay: s.relay.clone(),
                    method,
                    first_seen_ms: s.first_seen_ms,
                })
            };
            seen.iter().map(item).collect::<Result<_, _>>().map(Some)
        };
        rows.iter().map(relays).collect()
    }
}
