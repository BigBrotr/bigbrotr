-- The events whose first body row has an insert day of {d1} to {d2}, one slice {a} to {b} of created_at with the ids
-- {i} to {j} (docs/spec/statistics.md#day-job), from the copy of their bodies. What is new is found in events, never in
-- sightings (docs/spec/statistics.md#no-sighting): a body stored before {d1} is in day_known. Level, tags, facets and
-- receipt are those of the row that FINAL keeps. The arrival is from day_events, or the end of the insert day of an
-- event with no sighting.
INSERT INTO day_new_slice
SELECT e.kind, e.pubkey, e.created_at, e.id, e.content_len, e.kept.1, e.kept.2, e.fi,
       if(de.x = 0, toDateTime64(toDate(e.fi) + 1, 3, 'UTC'), de.fs) AS arrival,
       has({removed_ev:Array(UInt32)},
           multiIf(e.created_at < 1577836800, 0, e.created_at >= 2208988800, 1,
                   toYYYYMM(toDateTime(least(e.created_at, 4294967295))))) AS readded,
       e.kept.3, e.kept.4
FROM (
  SELECT created_at, id, kind, pubkey, any(content_len) AS content_len, argMax((level, tags, facets, receipt), ver) AS kept,
         min(ins) AS fi
  FROM day_bodies
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND (created_at, id) NOT IN (
      SELECT created_at, id FROM day_known
      WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
  GROUP BY created_at, id, kind, pubkey
) AS e
LEFT JOIN (
  SELECT created_at, id, x, fs FROM day_events
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
) AS de ON de.created_at = e.created_at AND de.id = e.id AND de.x = e.fi
SETTINGS optimize_aggregation_in_order = 1
