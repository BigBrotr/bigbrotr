//! The one count of sightings (docs/spec/statistics.md#sighting-count), with the relays that they are on and the time
//! of the first and the last arrival: `status`, `/v1/status`, `doctor` and the pages print what this function gives, so
//! no two of them differ.

use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::{Missing, MissingWord, Sightings};
use bigbrotr_core::unix_ms;
use bigbrotr_store::client::Client;
use bigbrotr_store::reading::{Read, Reading};
use clickhouse::error::Error;
use tokio::time::{Instant, timeout_at};

use crate::error::date;
use crate::walk::SIGHTING_ROWS;
use crate::{Budget, Query};

/// How long a screen waits for all of it (start value): it is one line of many, and a slow engine holds none of the
/// others. The read of a closed day takes some milliseconds, and on a loaded host a few of them over 1 s.
const WITHIN: Duration = Duration::from_secs(3);
/// So long the read of each pair may take of it (start value).
const SCAN: Duration = Duration::from_secs(1);
/// The rows that each other statement of it may read: those of a visitor, whose page has the same number.
const ROWS: Option<u64> = Some(Budget::ANONYMOUS.max_rows_to_read);
/// So many rows of the table `sightings` are read before the first closed day (start value): 2 M rows took 0.6 s with 2
/// threads on the loaded development host, 4 M took 1.9 s.
const FIRST_DAY: u64 = 2_000_000;

trait Limited: Fn(&str, Duration, Option<u64>) -> Read {}
impl<F: Fn(&str, Duration, Option<u64>) -> Read> Limited for F {}

/// The relays, and the ms of the first and the last arrival.
type Arrivals = (u64, Option<i64>, Option<i64>);

/// Up to the last closed insert day, from the statistics, which hold no row of a sighting; before the first one, of the
/// record as it is. `ch`: the client of a user that takes a setting, as `reader` does and `reader_public` does not.
pub async fn sightings(ch: &Client) -> Sightings {
    read(|sql, left, rows| Reading::from(ch.clone()).limited(left, rows).query(sql)).await
}

/// `sightings` by the statements that `limited` makes of a text, with the time and the rows that it may take.
async fn read(limited: impl Limited) -> Sightings {
    let ends = Instant::now() + WITHIN;
    let read = async {
        match closed(&limited).await? {
            Some(found) => Ok(found),
            None => first_day(&limited, ends).await,
        }
    };
    let read: Result<Result<Sightings, Error>, _> = timeout_at(ends, read).await;
    match read {
        Ok(Ok(found)) => found,
        _ => Sightings::none(MissingWord::NotRead),
    }
}

/// Before the first closed day: each pair once while a read of `FIRST_DAY` rows holds them all, and from there on no
/// count, but the most that it can be. The read of the pairs ends at `ends`, the end of all, so the most is said then too.
async fn first_day(limited: &impl Limited, ends: Instant) -> Result<Sightings, Error> {
    let now = unix_ms(SystemTime::now());
    let (rows, imports): (u64, u64) = limited(SIGHTING_ROWS, WITHIN, ROWS).fetch_one().await?;
    let ends = ends.min(Instant::now() + SCAN);
    if rows <= FIRST_DAY
        && let Ok(Ok(found)) = timeout_at(ends, so_far(limited)).await
    {
        return Ok(found);
    }
    Ok(match (rows, imports) {
        // 0 is a number only of a record that keeps its sightings, and the scan did not say that it does
        (0, _) => Sightings::none(MissingWord::NotRead),
        (_, 0) => Sightings::at_most(rows, now),
        // only a read of each row knows those that name no relay
        _ => Sightings::none(MissingWord::NotYet),
    })
}

/// `Arrivals` from the columns `relay`, `first` and `last`.
fn arrivals(relay: &str, first: &str, last: &str) -> String {
    format!(
        "uniqExact({relay}), toUnixTimestamp64Milli(minOrNull({first})), toUnixTimestamp64Milli(maxOrNull({last}))"
    )
}

/// `None` before the first closed day.
async fn closed(limited: &impl Limited) -> Result<Option<Sightings>, Error> {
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
    let row: Row = limited(&sql, WITHIN, ROWS).fetch_one().await?;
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
/// none of this installation.
async fn so_far(limited: &impl Limited) -> Result<Sightings, Error> {
    let sql = format!(
        "SELECT assumeNotNull((SELECT count() FROM (SELECT 1 FROM events LIMIT 1))), count(), {} FROM ( \
           SELECT dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canon, \
             minOrNullIf(first_seen, src = 0) AS at \
           FROM sightings WHERE relay NOT IN (SELECT id FROM relays WHERE network = 'import') \
           GROUP BY created_at, id, canon)",
        arrivals("canon", "at", "at")
    );
    let now = unix_ms(SystemTime::now());
    type Row = (u64, u64, u64, Option<i64>, Option<i64>);
    let row: Row = limited(&sql, SCAN, Some(FIRST_DAY)).fetch_one().await?;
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
        count_at_most: None,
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
    /// `sightings` of this record, the same for every caller: it counts the rows that the engine hides from a visitor too,
    /// and names nobody.
    pub async fn sightings(&self) -> Sightings {
        let q = self.whole();
        read(|sql, left, rows| q.statement(sql, left, rows, "query sightings".to_owned())).await
    }
}

#[cfg(test)]
mod tests {
    use bigbrotr_store::Store;
    use bigbrotr_store::testkit::TempDb;

    use super::*;

    /// So many pairs of one relay, each one row.
    const PAIRS: u64 = 100_000;

    /// A record with no closed day, and its reads as `reader`.
    async fn a_first_day() -> (TempDb, Store) {
        let db = TempDb::new().await;
        let loader = format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name());
        let rows = format!(
            "INSERT INTO sightings SELECT 1700000000 + number, toFixedString(toString(number), 32), 1, 'live', 0, \
             now64(3), 1, 1 FROM numbers({PAIRS})"
        );
        // the user of the dictionary of the relay map (docs/spec/security.md#secrets), which every test makes
        let user = "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'";
        for sql in [user, &loader, &rows] {
            db.clickhouse().query(sql).execute().await.unwrap();
        }
        let store = db.store_as(&db.reader().await).await;
        (db, store)
    }

    fn limited_by(ch: &Client) -> impl Limited {
        move |sql: &str, left: Duration, rows: Option<u64>| {
            Reading::from(ch.clone()).limited(left, rows).query(sql)
        }
    }

    // Property: the number of the rows is not below the pairs, and no row of the table is read for it, also after a prune,
    // which hides rows with a lightweight delete. Source of truth: the rows written here, and the `read_rows` of the
    // engine.
    #[tokio::test]
    async fn the_rows_are_known_with_no_read_of_them() {
        let (db, store) = a_first_day().await;
        let limited = limited_by(store.clickhouse());
        for pairs in [PAIRS, PAIRS / 2] {
            let prune = format!("DELETE FROM sightings WHERE created_at >= 1700000000 + {pairs}");
            db.clickhouse().query(&prune).execute().await.unwrap();
            let read = limited(SIGHTING_ROWS, WITHIN, ROWS);
            let (rows, read) = read.fetch_counted::<(u64, u64)>().await.unwrap();
            assert!(rows[0].0 >= pairs, "{rows:?} of {pairs}");
            assert!(read < 1_000, "{read} rows are read for {pairs} pairs");
        }
    }

    // Property: where the time of all ends in the read of the pairs, the answer is the most that the count can be, and no
    // failure of the engine. Source of truth: the rows written here.
    #[tokio::test]
    async fn the_most_is_said_when_the_time_ends_in_the_scan() {
        let (_db, store) = a_first_day().await;
        let limited = limited_by(store.clickhouse());
        let found = first_day(&limited, Instant::now()).await.unwrap();
        let at = found.so_far_ms.unwrap();
        assert_eq!(found, Sightings::at_most(PAIRS, at));
    }
}
