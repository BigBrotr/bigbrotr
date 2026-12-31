//! What a live arrival is, for every question of when an event came to a relay.

use super::Source;

/// One row for each address, of the events that came live from the day `{first}` to `{last}`, the 1st of January 1970: ever.
/// One piece of the record: `created_at` from `{from_s}` to `{to_s}`, the id from `{from_id}` to `{to_id}`. The relay map is
/// that of the version `{map}`, as a value, so a later one changes no count that runs, and the rows come in the order of the
/// key of `sightings`.
///
/// An event of a month or a kind that a removal took can have been counted before it went, so it is in no row when it comes
/// again; one of a kind is dated after the day of the removal to be a new one. Nor is an event that a removal takes now, of
/// which a part of the arrivals can be gone.
pub(super) const LIVE_ARRIVAL: Source = Source {
    table: "sightings",
    view: "\
CREATE OR REPLACE VIEW live_arrival AS
WITH
  (SELECT (groupArray(relay), groupArray(canonical)) FROM (
     SELECT relay, argMax(canonical, version) AS canonical FROM bigbrotr.relay_canon
     WHERE version <= {map:UInt32} GROUP BY relay)) AS map,
  (SELECT (months, kinds) FROM bigbrotr.removed_whole) AS gone
SELECT created_at, id, kind, toStartOfMonth(toDateTime(least(created_at, 4294967295), 'UTC')) AS month,
       transform(relay, map.1, map.2, relay) AS canonical, toUnixTimestamp64Milli(first_seen) AS at_ms
FROM bigbrotr.sightings
WHERE created_at BETWEEN {from_s:UInt64} AND {to_s:UInt64} AND id BETWEEN unhex({from_id:String}) AND unhex({to_id:String})
  AND method IN ('live', 'live_auth') AND src = 0
  AND relay NOT IN (SELECT id FROM bigbrotr.relays WHERE network = 'import')
  AND NOT has(gone.1, multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1, toYYYYMM(month)))
  AND NOT arrayExists(k -> k.1 = kind AND created_at < toUnixTimestamp(toDateTime(k.2 + 1, 'UTC'))
                           AND (k.3 = 0 OR toYYYYMM(month) < k.3), gone.2)
  AND (created_at, id) NOT IN (
    SELECT created_at, id FROM bigbrotr.prune_keys
    WHERE created_at BETWEEN {from_s:UInt64} AND {to_s:UInt64} AND id BETWEEN unhex({from_id:String}) AND unhex({to_id:String}))
  -- an arrival is written on its day or just after midnight
  AND ({first:Date} = toDate(0) OR (created_at, id) IN (
    SELECT created_at, id FROM bigbrotr.sightings
    WHERE created_at BETWEEN {from_s:UInt64} AND {to_s:UInt64}
      AND id BETWEEN unhex({from_id:String}) AND unhex({to_id:String})
      AND method IN ('live', 'live_auth') AND src = 0
      AND ins BETWEEN toUInt16({first:Date}) AND toUInt16({last:Date}) + 1
      AND toDate(first_seen, 'UTC') BETWEEN {first:Date} AND {last:Date}))",
    // By a sample, straight from the table: it reads no id and groups nothing, so it fits where the piece did not.
    middle: "\
SELECT arraySort(groupArraySample(999)(created_at) AS some)[intDiv(length(some) + 1, 2)]
FROM sightings
WHERE created_at BETWEEN {from_s:UInt64} AND {to_s:UInt64} AND method IN ('live', 'live_auth') AND src = 0
  AND ({first:Date} = toDate(0) OR ins BETWEEN toUInt16({first:Date}) AND toUInt16({last:Date}) + 1)",
    // Over all of the record, for a new map comes once in a week and a count of all costs many times that. Not by the index of
    // the addresses: the engine asks it for each address and granule before it reads, with 131 MiB in place of 6 for 11,263
    // addresses and 200 million rows.
    moved: "\
SELECT 1
FROM sightings
WHERE method IN ('live', 'live_auth') AND src = 0 AND relay IN (
  SELECT relay FROM relay_canon WHERE version <= {map:UInt32} GROUP BY relay
  HAVING argMax(canonical, version)
         != if(min(version) <= {from:UInt32}, argMaxIf(canonical, version, version <= {from:UInt32}), relay))
LIMIT 1
SETTINGS use_skip_indexes = 0",
};
