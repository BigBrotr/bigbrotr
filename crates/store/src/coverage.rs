//! What collect reads of the record when it starts and at its ticks: what each relay gave on the last closed day and sends
//! live, and what a prune took. In `window`: how many relays gave their history of a time.

mod window;

use std::collections::{HashMap, HashSet};

use bigbrotr_core::policy::Removed;
pub(crate) use bigbrotr_core::unix_ms;
use bigbrotr_core::{Kind, RelayId, clock};

use crate::ops::prune::Select;
use crate::{Error, Store, ch_error};

pub use window::{CoverageAt, Covered};

impl Store {
    /// The kinds with an event in the record, the one with the most rows first.
    pub async fn record_kinds(&self) -> Result<Vec<Kind>, Error> {
        let kinds: Vec<u16> = self
            .clickhouse()
            .query("SELECT kind FROM events GROUP BY kind ORDER BY count() DESC, kind")
            .fetch_all()
            .await
            .map_err(ch_error("read the kinds of the record"))?;
        Ok(kinds.into_iter().map(Kind).collect())
    }

    /// The events that each relay gave live in the last 24 hours, so a history that came does not count; of a reading that
    /// began before them its share by time. A relay that gave none is not here.
    pub async fn gave_last_day(&self) -> Result<HashMap<RelayId, u64>, Error> {
        let rows: Vec<(u32, u64)> = self
            .clickhouse()
            .query(
                "WITH fromUnixTimestamp64Milli(?) - INTERVAL 1 DAY AS since \
                 SELECT relay_url_id, toUInt64(sum(events_received * least(1, dateDiff('millisecond', since, ended_at) \
                                            / greatest(1, dateDiff('millisecond', started_at, ended_at))))) AS events \
                 FROM readings FINAL \
                 WHERE looks_at = 'live' AND started_at >= since - INTERVAL 90 DAY AND ended_at > since \
                 GROUP BY relay_url_id HAVING events > 0",
            )
            .bind(clock::now_ms())
            .fetch_all()
            .await
            .map_err(ch_error("read the events of the last day by relay"))?;
        Ok(rows.into_iter().map(|(r, n)| (RelayId(r), n)).collect())
    }

    /// The bytes that each relay sends live in a day: the mean of the last 7 days in which it was live, of its live
    /// readings of the last 90 days. A relay that was live for less than an hour is not here.
    pub async fn live_day_bytes(&self) -> Result<HashMap<RelayId, u64>, Error> {
        let rows: Vec<(u32, u64)> = self
            .clickhouse()
            .query(
                "SELECT relay_url_id, toUInt64(sum(bytes_received) * 86400 / sum(s)) FROM ( \
                   SELECT relay_url_id, bytes_received, ended_at, dateDiff('second', started_at, ended_at) AS s, \
                     max(ended_at) OVER (PARTITION BY relay_url_id) AS last \
                   FROM readings FINAL \
                   WHERE looks_at = 'live' AND started_at >= toDateTime(?, 'UTC') - INTERVAL 90 DAY) \
                 WHERE ended_at > last - INTERVAL 7 DAY GROUP BY relay_url_id HAVING sum(s) >= 3600",
            )
            .bind(clock::now_ms() / 1_000)
            .fetch_all()
            .await
            .map_err(ch_error("read the live bytes of each relay"))?;
        Ok(rows.into_iter().map(|(r, n)| (RelayId(r), n)).collect())
    }

    /// The partitions whose events a prune took by whole months, and the partition below which one took events by their
    /// kind, 0 for none (docs/spec/data.md#prune): history does not ask these seconds again, and a comparison of ids there
    /// would bring back what went.
    pub async fn pruned_partitions(&self) -> Result<(HashSet<u32>, u32), Error> {
        let (months, below): (Vec<u32>, u32) = self
            .clickhouse()
            .query(
                "SELECT groupUniqArrayArrayIf(JSONExtract(arg, 'Array(UInt32)'), what IN ('months', 'provenance', 'keep')), \
                   maxIf(if(JSONHas(arg, 'before'), toUInt32(JSONExtractUInt(arg, 'before')), \
                            toYYYYMM(addMonths(toDate(at, 'UTC'), 1))), what = 'kind') \
                 FROM prune_log FINAL",
            )
            .fetch_one()
            .await
            .map_err(ch_error("read the months that a prune took"))?;
        Ok((months.into_iter().collect(), below))
    }

    /// The events that a `prune` by author or by id took (docs/spec/data.md#stays-removed): of a row in any state, as the
    /// row is there before the first of them goes.
    pub async fn removed(&self) -> Result<Removed, Error> {
        let rows: Vec<(String, String, u32)> = self
            .clickhouse()
            .query(
                "SELECT toString(what), arg, toUnixTimestamp(at) FROM prune_log FINAL \
                 WHERE what IN ('author', 'id')",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read what a prune took by name"))?;
        let mut removed = Removed::default();
        for (what, arg, at) in rows {
            match Select::parse(&what, &arg) {
                Some(Select::Author(author)) => {
                    let last = removed.authors.entry(author).or_default();
                    *last = u64::from(at).max(*last);
                }
                Some(Select::Id(id)) => _ = removed.ids.insert(id),
                Some(Select::Kind { .. }) | None => {}
            }
        }
        Ok(removed)
    }
}
