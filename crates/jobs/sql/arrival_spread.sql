-- The arrival spread across relays (docs/spec/statistics.md#arrival-spread) of the events whose first local live arrival
-- was 8 days before an insert day of {d1} to {d2}, so that their 7 days have ended, for one slice {a} to {b} of
-- created_at with the ids {i} to {j}: the time from the first to the last first live arrival per canonical relay. A live
-- row is written on the day of its arrival or just after midnight. {every}: every event, as a rebuild reads them. An
-- event of a removed month ({removed_sg}) that came again is in no row: it can be counted already. {sightings} and
-- {canon}: as in day_pairs.sql.
INSERT INTO arrival_spread_slice
SELECT toYYYYMM(toDateTime(least(created_at, 4294967295))) AS month, kind,
       multiIf(k >= 50, 50, k >= 20, 20, k >= 10, 10, k >= 5, 5, k >= 3, 3, 2) AS kb,
       if(s = 0, 0, toInt8(floor(log2(s))) + 1) AS b, f + 8 AS ins, count() AS n
FROM (
  SELECT created_at, any(kind) AS kind,
         mapValues(minMap(map(dictGetOrDefault({canon:String}, 'canonical', toUInt64(relay), relay),
                              toUnixTimestamp64Milli(first_seen)))) AS ts,
         arrayMin(ts) AS t0, toUInt16(intDiv(t0, 86400000)) AS f,
         arrayFilter(t -> t <= t0 + 604800000, ts) AS w, length(w) AS k, arrayMax(w) - t0 AS s
  FROM {sightings:Identifier}
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d2:UInt16} AND method IN ('live', 'live_auth') AND src = 0
    AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
    AND ({every:Bool} OR (created_at, id) IN (
      SELECT created_at, id FROM {sightings:Identifier}
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
        AND ins BETWEEN toInt32({d1:UInt16}) - 8 AND toInt32({d2:UInt16}) - 7
        AND intDiv(toUnixTimestamp(first_seen), 86400) BETWEEN toInt32({d1:UInt16}) - 8 AND toInt32({d2:UInt16}) - 8
        AND method IN ('live', 'live_auth') AND src = 0))
    AND NOT has({removed_sg:Array(UInt32)},
                multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                        toYYYYMM(toDateTime(least(created_at, 4294967295)))))
  GROUP BY created_at, id
  HAVING f + 8 BETWEEN {d1:UInt16} AND {d2:UInt16} AND k >= 2
)
GROUP BY month, kind, kb, b, ins
SETTINGS optimize_aggregation_in_order = 1
