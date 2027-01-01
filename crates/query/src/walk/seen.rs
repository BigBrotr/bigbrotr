//! `with=relays` (docs/spec/api.md#res-events): the sightings of the events of a page, by the key of `sightings`.

use std::collections::HashMap;

use bigbrotr_core::Method;
use bigbrotr_core::doc::SeenOn;
use bigbrotr_store::lookup::RelayPlace;
use clickhouse::Row;
use serde::Deserialize;
use serde::de::IntoDeserializer;
use serde::de::value::Error as Unknown;

use super::{Body, Reads, join};
use crate::ReadError;
use crate::filter::Filter;
use crate::provenance::{self, Days};

/// The sightings of one event by one relay and method, of any access and import run, as `bb.sightings_of` has them.
#[derive(Row, Deserialize)]
struct Seen {
    id: String,
    relay: String,
    /// Its registry number.
    number: u32,
    method: String,
    first_seen_ms: i64,
    /// The insert days of those of this installation.
    days: Vec<u16>,
}

/// The most sightings of a page (docs/spec/api.md#page-bytes); an event with more is alone on its page.
pub(super) const PAGE_SEEN: usize = 10_000;

/// The read of the sightings of `rows`, items in the order of the page, with the settings of the walk
/// (`Query::settings`): the first `most` rows, and the others of the last event of them.
pub(super) fn read(rows: &[&Body], most: usize, settings: &str) -> String {
    let keys = rows
        .iter()
        .map(|b| format!("({}, unhex('{}'))", b.created_at, b.id));
    let ids = rows.iter().map(|b| format!("'{}'", b.id));
    format!(
        "SELECT lower(hex(s.id)) AS id, r.url AS relay, r.id AS number, replaceOne(toString(s.method), '_auth', '') AS method, \
         toUnixTimestamp64Milli(min(s.first_seen)) AS first_seen_ms, groupUniqArrayIf(s.insert_day, s.src = 0) AS days \
         FROM bigbrotr.sightings AS s FINAL INNER JOIN bigbrotr.relay_urls AS r \
         ON r.id = dictGetOrDefault('bigbrotr.relay_of_url_now', 'relay_id', toUInt64(s.relay), s.relay) \
         WHERE (s.created_at, s.id) IN ({}) GROUP BY s.id, r.url, r.id, method \
         ORDER BY indexOf([{}], id) LIMIT {most} WITH TIES {settings}",
        join(keys),
        join(ids)
    )
}

/// Whether nothing says where `body` was seen: it was written on a day of `off`, and no sighting of that day was
/// (docs/spec/api.md#res-event).
fn is_not_recorded(body: &Body, seen: &[Seen], off: &[Days]) -> bool {
    let is_off = |(first, last): &Days| (*first..=*last).contains(&body.insert_day);
    off.iter().any(is_off) && !seen.iter().any(|s| s.days.contains(&body.insert_day))
}

impl Reads<'_> {
    /// The relays of each of the first of `rows` that the page has room for (`PAGE_SEEN`), by the first sighting, then by
    /// place (`RelayPlace`); `None` where provenance was off. A page with no sighting yet takes one event with any number.
    /// `sql` is the `read` of `rows` for `most` sightings, which was let through.
    pub(super) async fn relays_of(
        &mut self,
        f: &Filter,
        rows: &[&Body],
        (sql, most): (&str, usize),
    ) -> Result<Vec<Option<Vec<SeenOn>>>, ReadError> {
        let off = provenance::days_off(&self.fetch(provenance::STARTS, f).await?);
        let mut of: HashMap<String, Vec<Seen>> = HashMap::new();
        let found: Vec<Seen> = self.read(sql, f).await?;
        // a full read ends at its last event: nothing is known of those after it
        let last = found.last().filter(|_| found.len() >= most);
        let last = last.and_then(|last| rows.iter().position(|b| b.id == last.id));
        let rows = last.map_or(rows, |last| &rows[..=last]);
        for seen in found {
            of.entry(seen.id.clone()).or_default().push(seen);
        }
        let (is_first, mut n) = (self.seen == 0, 0);
        for body in rows {
            let seen = self.seen + of.get(&body.id).map_or(0, Vec::len);
            if seen > PAGE_SEEN && !(is_first && n == 0) {
                break;
            }
            (self.seen, n) = (seen, n + 1);
        }
        let rows = &rows[..n];
        for seen in of.values_mut() {
            let place = |s: &Seen| RelayPlace::of(&s.relay, s.number);
            seen.sort_by_cached_key(|s| (s.first_seen_ms, place(s), s.method.clone()));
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
