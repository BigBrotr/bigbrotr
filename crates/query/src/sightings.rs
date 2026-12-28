//! The one count of sightings (docs/spec/statistics.md#sighting-count), with the relays that they are on and the time
//! of the first and the last arrival: `status`, `/v1/status`, `doctor` and the pages print what this function gives, so
//! no two of them differ.

use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{Missing, MissingWord, Sightings};
use bigbrotr_core::unix_ms;
use bigbrotr_store::client::Client;
use clickhouse::error::Error;
use tokio::time::{Instant, timeout_at};

use crate::Query;
use crate::error::date;

/// How long a screen waits for all of it (start value): it is one line of many, and a slow engine holds none of the
/// others. The read of a closed day takes some milliseconds.
const WITHIN: Duration = Duration::from_secs(1);
/// So many rows of the table `sightings` are read before the first closed day (start value): 2 M rows took 0.6 s with 2
/// threads on the loaded development host, 4 M took 1.9 s.
const FIRST_DAY: u64 = 2_000_000;

/// The relays, and the ms of the first and the last arrival.
type Arrivals = (u64, Option<i64>, Option<i64>);

/// Up to the last closed insert day, from the statistics, which hold no row of a sighting; before the first one, what
/// a read of `FIRST_DAY` rows can count of the record. `ch`: the client of a user that takes a setting, as that of each
/// role does and `reader_public` does not.
pub async fn sightings(ch: &Client) -> Sightings {
    let ends = Instant::now() + WITHIN;
    match timeout_at(ends, closed(ch)).await {
        Ok(Ok(Some(found))) => found,
        Ok(Ok(None)) => match timeout_at(ends, so_far(ch)).await {
            Ok(Ok(found)) => found,
            // Too many rows for this read, or for its time.
            _ => Sightings::none(MissingWord::NotYet),
        },
        _ => Sightings::none(MissingWord::NotRead),
    }
}

/// `Arrivals` from the columns `relay`, `first` and `last`.
fn arrivals(relay: &str, first: &str, last: &str) -> String {
    format!(
        "uniqExact({relay}), toUnixTimestamp64Milli(minOrNull({first})), toUnixTimestamp64Milli(maxOrNull({last}))"
    )
}

/// `None` before the first closed day.
async fn closed(ch: &Client) -> Result<Option<Sightings>, Error> {
    // The day job adds a day to `seen_day` first, so what `relay_span` holds is up to `day`; it is ahead only while the
    // step of `seen_day` fails. Two rows of a relay that no merge has joined change no minimum, no maximum and no set.
    let sql = format!(
        "WITH (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'seen_day') AS counted, \
           (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'relay_span') AS held, least(counted, held) AS day \
         SELECT assumeNotNull(toUInt16(day)), assumeNotNull(held > counted), n.events, n.pairs, r.* \
         FROM (SELECT sum(events) AS events, sum(events_on_relays) AS pairs FROM seen_day FINAL WHERE ins <= day) AS n \
         CROSS JOIN (SELECT {} FROM relay_span) AS r",
        arrivals("relay", "first_seen", "last_seen")
    );
    type Row = (u16, u8, u64, u64, u64, Option<i64>, Option<i64>);
    let row: Row = ch.query(&sql).fetch_one().await?;
    let (day, ahead, events, count, relays, first, last) = row;
    if day == 0 {
        return Ok(None);
    }
    let as_of = date(day.into());
    if ahead == 1 {
        return Ok(Some(Sightings::count_alone(count, as_of)));
    }
    let found = counted(events > 0, count, (relays, first, last));
    let as_of = found.count.map(|_| as_of);
    Ok(Some(Sightings { as_of, ..found }))
}

/// Of every sighting now, by the rules of the statistics: the pseudo relay of an import is no relay, and its time is
/// none of this installation. The map of the relays is read as a table: the users of collect and census have no
/// `dictGet`.
async fn so_far(ch: &Client) -> Result<Sightings, Error> {
    let sql = format!(
        "SELECT assumeNotNull((SELECT count() FROM (SELECT 1 FROM events LIMIT 1))), count(), {} FROM ( \
           SELECT if(c.canonical = 0, s.relay, c.canonical) AS canon, minOrNullIf(s.first_seen, s.src = 0) AS at \
           FROM sightings AS s \
           LEFT ANY JOIN (SELECT toUInt32(relay) AS relay, canonical FROM canon) AS c ON c.relay = s.relay \
           WHERE s.relay NOT IN (SELECT id FROM relays WHERE network = 'import') \
           GROUP BY s.created_at, s.id, canon) \
         SETTINGS max_rows_to_read = {FIRST_DAY}, max_execution_time = {}",
        arrivals("canon", "at", "at"),
        WITHIN.as_secs()
    );
    let now = unix_ms(SystemTime::now());
    type Row = (u64, u64, u64, Option<i64>, Option<i64>);
    let row: Row = ch.query(&sql).fetch_one().await?;
    let (events, count, relays, first, last) = row;
    let found = counted(events > 0, count, (relays, first, last));
    let so_far_ms = found.count.map(|_| now);
    Ok(Sightings { so_far_ms, ..found })
}

/// The document of `count` sightings, with no cut yet; `events`: the record has one.
fn counted(events: bool, count: u64, (relays, first_seen_ms, last_seen_ms): Arrivals) -> Sightings {
    if events && count == 0 {
        // Events on no relay: their provenance was never recorded.
        return Sightings::none(MissingWord::NotRecorded);
    }
    Sightings {
        count: Some(count),
        relays: Some(relays),
        first_seen_ms,
        last_seen_ms,
        span_s: first_seen_ms
            .zip(last_seen_ms)
            .map(|(first, last)| first.abs_diff(last) / 1000),
        as_of: None,
        so_far_ms: None,
        missing: Missing::default(),
    }
}

impl Query {
    /// `sightings` of this record.
    pub async fn sightings(&self) -> Sightings {
        sightings(self.store.clickhouse()).await
    }
}
