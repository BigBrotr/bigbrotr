//! The one count of sightings (docs/spec/statistics.md#sighting-count), with the relays that they are on and the time of
//! the first and the last arrival: `status`, `/v1/status`, `doctor` and the pages print what this function gives, so no
//! two of them differ.

use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{Missing, MissingWord, Sightings};
use bigbrotr_core::unix_ms;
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

/// The relays, the first and the last arrival, and the ms between them.
type Arrivals = (u64, Option<String>, Option<String>, Option<i64>);

/// Up to the last closed insert day, from the statistics, which hold no row of a sighting; before the first one, what
/// a read of `FIRST_DAY` rows can count of the record. `ch`: the client of a user that takes a setting, as `reader` does
/// and `reader_public` does not.
pub async fn sightings(ch: &clickhouse::Client) -> Sightings {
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

/// The first and the last of the arrivals `first` and `last` of each relay `relay`, as `Arrivals`.
fn arrivals(relay: &str, first: &str, last: &str) -> String {
    let form = "'%Y-%m-%dT%H:%i:%SZ', 'UTC'";
    format!(
        "uniqExact({relay}), formatDateTime(minOrNull({first}) AS a, {form}), formatDateTime(maxOrNull({last}) AS b, {form}), \
         toUnixTimestamp64Milli(b) - toUnixTimestamp64Milli(a)"
    )
}

/// `None` before the first closed day.
async fn closed(ch: &clickhouse::Client) -> Result<Option<Sightings>, Error> {
    // The day job adds a day to `seen_day` first, so what `relay_span` holds is up to `day`; it is ahead only while the
    // step of `seen_day` fails. Two rows of a relay that no merge has joined change no minimum, no maximum and no set.
    let sql = format!(
        "WITH (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'seen_day') AS counted, \
           (SELECT max(done_ins) FROM derived_state FINAL WHERE tbl = 'relay_span') AS held, least(counted, held) AS day \
         SELECT toUInt16(day), held > counted, n.events, n.pairs, r.* \
         FROM (SELECT sum(events) AS events, sum(events_on_relays) AS pairs FROM seen_day FINAL WHERE ins <= day) AS n \
         CROSS JOIN (SELECT {} FROM relay_span) AS r",
        arrivals("relay", "first_seen", "last_seen")
    );
    type Row = (
        u16,
        u8,
        u64,
        u64,
        u64,
        Option<String>,
        Option<String>,
        Option<i64>,
    );
    let row: Row = ch.query(&sql).fetch_one().await?;
    let (day, ahead, events, count, relays, first, last, span) = row;
    if day == 0 {
        return Ok(None);
    }
    let as_of = date(day.into());
    if ahead == 1 {
        return Ok(Some(Sightings::count_alone(count, as_of)));
    }
    let found = counted(events > 0, count, (relays, first, last, span));
    let as_of = found.count.map(|_| as_of);
    Ok(Some(Sightings { as_of, ..found }))
}

/// Of every sighting now, by the rules of the statistics: the pseudo relay of an import is no relay, and its time is none
/// of this installation.
async fn so_far(ch: &clickhouse::Client) -> Result<Sightings, Error> {
    let sql = format!(
        "SELECT (SELECT count() FROM (SELECT 1 FROM events LIMIT 1)), count(), {} FROM ( \
           SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canon, \
             minOrNullIf(first_seen, src = 0) AS at \
           FROM sightings WHERE relay NOT IN (SELECT id FROM relays WHERE network = 'import') \
           GROUP BY created_at, id, canon) \
         SETTINGS max_rows_to_read = {FIRST_DAY}, max_threads = 2, max_execution_time = {}",
        arrivals("canon", "at", "at"),
        WITHIN.as_secs()
    );
    let now = unix_ms(SystemTime::now());
    type Row = (u64, u64, u64, Option<String>, Option<String>, Option<i64>);
    let row: Row = ch.query(&sql).fetch_one().await?;
    let (events, count, relays, first, last, span) = row;
    let found = counted(events > 0, count, (relays, first, last, span));
    let so_far_ms = found.count.map(|_| now);
    Ok(Sightings { so_far_ms, ..found })
}

/// The document of `count` sightings, with no cut yet; `events`: the record has one.
fn counted(events: bool, count: u64, (relays, first_seen, last_seen, span): Arrivals) -> Sightings {
    if events && count == 0 {
        // Events on no relay: their provenance was never recorded.
        return Sightings::none(MissingWord::NotRecorded);
    }
    Sightings {
        count: Some(count),
        relays: Some(relays),
        first_seen,
        last_seen,
        span_s: span.map(|ms| ms.unsigned_abs() / 1000),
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
