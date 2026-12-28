-- The events whose first body row has an insert day of {d1} to {d2}, one slice {a} to {b} of created_at with the ids
-- {i} to {j} (docs/spec/statistics.md#day-job), from the copy of their bodies. What is new is found in events, never in
-- sightings (docs/spec/statistics.md#no-sighting): an event with a body stored before {d1} has a row of that day in
-- day_bodies. Level, tags, d, facets and receipt are those of the row that FINAL keeps. The arrival is from day_events, or
-- the end of the insert day of an event with no sighting.
INSERT INTO day_new_slice
WITH
  -- the few events with more than one row: only these are grouped, because a group holds the tags of its event
  more AS (
    SELECT created_at, id FROM day_bodies
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    GROUP BY created_at, id HAVING count() > 1),
  arrivals AS (
    SELECT created_at, id, x, fs FROM day_events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
SELECT kind, pubkey, created_at, id, content_len, level, tags, d, fi,
       if(x = 0, toDateTime64(toDate(fi) + 1, 3, 'UTC'), fs) AS arrival,
       has({removed_ev:Array(UInt32)},
           multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                   toYYYYMM(toDateTime(least(created_at, 4294967295))))) AS readded,
       facets, receipt
FROM (
  SELECT e.*, a.x AS x, a.fs AS fs
  FROM (
    SELECT kind, pubkey, created_at, id, content_len, level, tags, d, facets, receipt, ins AS fi FROM day_bodies
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins >= {d1:UInt16} AND (created_at, id) NOT IN more) AS e
  LEFT JOIN arrivals AS a ON a.created_at = e.created_at AND a.id = e.id AND a.x = e.fi
  UNION ALL
  SELECT e.*, a.x, a.fs
  FROM (
    SELECT kind, pubkey, created_at, id, any(b.content_len) AS content_len, argMax(b.level, ver) AS level,
           argMax(b.tags, ver) AS tags, argMax(b.d, ver) AS d, argMax(b.facets, ver) AS facets,
           argMax(b.receipt, ver) AS receipt, min(ins) AS fi
    FROM day_bodies AS b
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND (created_at, id) IN more
    GROUP BY kind, pubkey, created_at, id HAVING fi >= {d1:UInt16}) AS e
  LEFT JOIN (SELECT * FROM arrivals WHERE (created_at, id) IN more) AS a
         ON a.created_at = e.created_at AND a.id = e.id AND a.x = e.fi)
-- small blocks: a read in order holds one of each part of its tables, as in day_pairs.sql
SETTINGS optimize_aggregation_in_order = 1, join_algorithm = 'full_sorting_merge', max_block_size = 1024
