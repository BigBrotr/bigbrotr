//! What `status census` counts since a time, the 24 h before its read (docs/spec/census.md#reading): discovery and the
//! life cycle, the median open of a set of relays and the write probe; and the own events kept at the read. `health
//! census` asks for `Store::census_status` every few seconds, so these reads are doors of their own.

use std::collections::HashMap;
use std::time::SystemTime;

use bigbrotr_core::RelayId;
use serde::Deserialize;

use super::count;
use crate::coverage::unix_ms;
use crate::pg::Again;
use crate::pg::rows::{candidate, own_events};
use crate::writer::COLLECT_METHOD;
use crate::{Error, Store, ch_error, pg_error};

/// Discovery and the life cycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Life {
    /// The relays and the candidates by `discovered_at`: a candidate that became a relay left its row, so none counts
    /// twice.
    pub discovered: u64,
    /// The `relay_state_log` rows with reason `validated`.
    pub validated: u64,
    /// The rows to state `alias` of an alias test or a re-test.
    pub aliases_found: u64,
    /// The rows that set health `down`: a row that finds the relay `down` changed its round outcome alone.
    pub went_down: u64,
    /// The rows that set health `up` on a relay whose row before has it `down`.
    pub came_back: u64,
}

/// The `write` rows of the write probe, by status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clickhouse::Row, Deserialize)]
pub struct Writes {
    /// The relays with a row.
    pub relays: u64,
    pub ok: u64,
    pub fail: u64,
    pub skip: u64,
    pub unknown: u64,
}

impl Store {
    /// Discovery and the life cycle since `since`, from one committed state.
    pub async fn life_since(&self, since: SystemTime) -> Result<Life, Error> {
        let at = "count discovery and the life cycle";
        self.postgres_run(Again::Always, |pg| async move {
            let r = pg
                .query_one(
                    "SELECT (SELECT count(*) FROM relay_url WHERE network <> 'import' AND discovered_at >= $1) \
                          + (SELECT count(*) FROM candidate WHERE discovered_at >= $1), \
                       count(*) FILTER (WHERE l.reason = 'validated'), \
                       count(*) FILTER (WHERE l.to_state = 'alias' AND l.reason IN ('alias-test', 'alias-retest')), \
                       count(*) FILTER (WHERE l.health = 'down' AND b.health IS DISTINCT FROM 'down'), \
                       count(*) FILTER (WHERE l.health = 'up' AND b.health = 'down') \
                     FROM relay_state_log l LEFT JOIN LATERAL \
                       (SELECT p.health FROM relay_state_log p \
                        WHERE l.health IN ('up', 'down') AND p.relay_url_id = l.relay_url_id AND p.at < l.at \
                        ORDER BY p.at DESC LIMIT 1) AS b ON true \
                     WHERE l.at >= $1",
                    &[&since],
                )
                .await
                .map_err(pg_error(at))?;
            Ok(Life {
                discovered: count(&r, 0, at)?,
                validated: count(&r, 1, at)?,
                aliases_found: count(&r, 2, at)?,
                went_down: count(&r, 3, at)?,
                came_back: count(&r, 4, at)?,
            })
        })
        .await
    }

    /// The URLs found to be no relay in the UTC day of `since` and after it, by reason (`candidate::expired_since`).
    pub async fn no_relay_since(&self, since: SystemTime) -> Result<Vec<(String, u64)>, Error> {
        self.postgres_run(Again::Always, |pg| candidate::expired_since(pg, since))
            .await
    }

    /// For each set of `sets`, in order, the median `ms` of the `ok` census `open` rows of its relays since `since`,
    /// of the nearest rank, so it is a measured `ms`; `None` with no such row.
    pub async fn open_p50_since<S: AsRef<[RelayId]>>(
        &self,
        sets: &[S],
        since: SystemTime,
    ) -> Result<Vec<Option<u32>>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct Opens {
            relay_url_id: u32,
            times: Vec<u32>,
        }
        let rows: Vec<Opens> = self
            .clickhouse()
            .query(&format!(
                "SELECT relay_url_id, groupArray(assumeNotNull(ms)) AS times FROM ( \
                   SELECT DISTINCT relay_url_id, at, ms FROM checks \
                   WHERE type = 'open' AND written_by < {COLLECT_METHOD} AND status = 'ok' AND ms IS NOT NULL \
                     AND at >= fromUnixTimestamp64Milli(?)) GROUP BY relay_url_id"
            ))
            .bind(unix_ms(since))
            .fetch_all()
            .await
            .map_err(ch_error("read the open times"))?;
        let of_relay: HashMap<u32, Vec<u32>> = rows
            .into_iter()
            .map(|r| (r.relay_url_id, r.times))
            .collect();
        Ok(sets
            .iter()
            .map(|set| {
                let of = set.as_ref().iter().filter_map(|r| of_relay.get(&r.0));
                median(of.flatten().copied().collect())
            })
            .collect())
    }

    /// The `write` rows since `since`.
    pub async fn writes_since(&self, since: SystemTime) -> Result<Writes, Error> {
        self.clickhouse()
            .query(
                "SELECT uniqExact(relay_url_id) AS relays, countIf(status = 'ok') AS ok, countIf(status = 'fail') AS fail, \
                   countIf(status = 'skip') AS skip, countIf(status = 'unknown') AS unknown \
                 FROM (SELECT DISTINCT relay_url_id, at, status FROM checks \
                       WHERE type = 'write' AND at >= fromUnixTimestamp64Milli(?))",
            )
            .bind(unix_ms(since))
            .fetch_one()
            .await
            .map_err(ch_error("count the rows of the write probe"))
    }

    /// The own events of the NIP-66 publication and their sends at `now` (`own_events::counts`).
    pub async fn own_events(&self, now: SystemTime) -> Result<own_events::Counts, Error> {
        self.postgres_run(Again::Always, |pg| own_events::counts(pg, now))
            .await
    }

    /// `own_events::by_relay`.
    pub async fn own_sends(&self, now: SystemTime) -> Result<Vec<own_events::RelaySends>, Error> {
        self.postgres_run(Again::Always, |pg| own_events::by_relay(pg, now))
            .await
    }
}

/// The value of rank ⌈n/2⌉.
fn median(mut ms: Vec<u32>) -> Option<u32> {
    let rank = ms.len().checked_sub(1)? / 2;
    Some(*ms.select_nth_unstable(rank).1)
}
